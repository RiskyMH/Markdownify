//! markdownify-core: format → Markdown conversion engine + job runner.
//!
//! Frontends (SwiftUI / WinUI 3 / Compose / GTK / CLI) embed this crate.
//! Non-Rust frontends use the typed C ABI in `ffi.rs`
//! (`core/include/markdownify.h`) or, for the Rust Linux frontend, call
//! this API directly. Long conversions
//! (transcription, folder batches) run on a worker thread and stream
//! `JobEvent`s — progress + text deltas. Frontends drain them either by
//! polling `poll_events` (the default: one uniform mechanism on every
//! platform, no per-language callback/thread bugs) or, when they already
//! own an event loop, by registering a push sink (`events::set_event_sink`
//! / `ffi::md_set_event_callback`) fed by one core-owned dispatcher
//! thread. The two modes must not be mixed per job.

mod classify;
pub mod convert;
pub mod engines;
pub mod events;
pub mod ffi;
mod modes;

pub use classify::{classify_path, scan_folder, FileClass};
pub use events::{clear_event_sink, set_event_sink, EventBatch};
pub use modes::{Category, FileKind};

use convert::{Asset, ConversionResult};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

/// Events streamed from a running job.
#[derive(Clone, Debug)]
pub enum JobEvent {
    /// `None` = indeterminate (unknown total — never invented). `Some` is a real fraction (pages, entries, files, segments). Frontends must render indeterminate UI for None.
    Progress {
        percent: Option<f32>,
        message: String,
    },
    /// The engine that produced (or is producing) the text: a
    /// non-terminal milestone carrying structured fields instead of a
    /// message prefix. `label` is a short human-readable engine name
    /// (frontends may localize it). `duration_ms` is the time since this
    /// job's previous milestone, stamped by the job runner (saturates at
    /// `u32::MAX`); 0 outside a job.
    Engine {
        kind: modes::EngineKind,
        label: String,
        duration_ms: u32,
    },
    OutputDelta {
        text: String,
    },
    /// Terminal marker: the Markdown itself is delivered only through
    /// the terminal snapshot's `output` field (poll response / batch).
    Completed,
    Failed {
        error: String,
    },
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

/// Frontend-facing snapshot of a job: the phase to render, the engine
/// to name, and the latest status detail. Maintained by the core so no
/// frontend re-derives it from message strings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobView {
    pub phase: modes::JobPhase,
    pub engine_kind: modes::EngineKind,
    pub engine_label: String,
    pub status_detail: String,
    /// When the job last emitted a Progress/Engine/OutputDelta event.
    /// The job runner uses it to stamp an Engine event's duration.
    pub(crate) last_milestone: Option<Instant>,
}

impl JobView {
    /// Fold one event into the view. Returns true when the event is a
    /// volatile transcription update (a bare speech/captions partial):
    /// the newest such value is the only one worth keeping.
    pub(crate) fn apply(&mut self, event: &JobEvent) -> bool {
        use modes::{EngineKind, JobPhase};
        match event {
            JobEvent::Engine { kind, label, .. } => {
                let streaming = matches!(kind, EngineKind::Speech | EngineKind::Captions);
                let in_streaming = matches!(self.phase, JobPhase::Speech | JobPhase::Captions);
                if streaming || !in_streaming {
                    self.phase = match kind {
                        EngineKind::Ocr => JobPhase::Ocr,
                        EngineKind::Speech => JobPhase::Speech,
                        EngineKind::Captions => JobPhase::Captions,
                        // Other engines have no phase of their own: the
                        // job is simply running (set_state already said so).
                        _ => JobPhase::Running,
                    };
                }
                // Engine precedence: speech and captions always replace
                // because they are the long single-stream operations whose
                // volatile partials must stay recognizable as volatile; an
                // OCR/text pass over an embedded asset must not mask the
                // live transcript. Every other engine only fills an empty
                // slot: the first non-speech engine is the document's main
                // engine, later passes are details.
                if streaming || self.engine_kind == EngineKind::None {
                    self.engine_kind = *kind;
                    self.engine_label = label.clone();
                }
                false
            }
            JobEvent::Progress { percent, message } => {
                self.status_detail = message.clone();
                // Volatile = a bare partial from a streaming speech/captions
                // engine. Engine milestones are their own event kind, so no
                // message-text heuristics are involved.
                percent.is_none() && matches!(self.phase, JobPhase::Speech | JobPhase::Captions)
            }
            JobEvent::OutputDelta { .. } => false,
            JobEvent::Completed => {
                self.phase = JobPhase::Done;
                false
            }
            JobEvent::Failed { error } => {
                self.phase = JobPhase::Failed;
                // The failure detail is the error itself, not the last
                // progress line (which would read "Opening .png").
                self.status_detail = error.clone();
                false
            }
            JobEvent::Cancelled => {
                self.phase = JobPhase::Cancelled;
                false
            }
        }
    }

    /// Reflect a job-state change (queued/running/terminal).
    pub(crate) fn set_state(&mut self, state: JobState) {
        use modes::JobPhase;
        self.phase = match state {
            JobState::Queued => JobPhase::Queued,
            JobState::Running => JobPhase::Running,
            JobState::Succeeded => JobPhase::Done,
            JobState::Failed => JobPhase::Failed,
            JobState::Cancelled => JobPhase::Cancelled,
        };
    }
}

/// Work category for scheduler limits (one heavy job of each kind at
/// a time; light text conversions may run several in parallel).
pub(crate) fn category_for_path(path: &Path) -> &'static str {
    let mut ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext.is_empty() {
        if let Some(sniffed) = crate::convert::sniff_extension(path) {
            ext = sniffed.to_string();
        }
    }
    match ext.as_str() {
        "mp3" | "wav" | "m4a" | "aac" | "flac" | "ogg" | "aiff" | "aif" | "opus" | "caf"
        | "m4b" | "mp4" | "mov" | "m4v" | "webm" | "mkv" | "avi" => "speech",
        "png" | "jpg" | "jpeg" | "tiff" | "tif" | "webp" | "gif" | "bmp" | "avif" | "heic"
        | "heif" | "jxl" | "tga" | "jp2" | "j2k" => "ocr",
        "pdf" => "pdf",
        "docx" | "xlsx" | "pptx" | "epub" | "odt" | "ods" | "odp" | "rtf" | "pages" | "numbers"
        | "key" | "ipynb" | "db" | "sqlite" | "sqlite3" | "db3" => "document",
        "zip" | "tar" | "gz" | "tgz" | "cbz" | "zst" | "7z" => "archive",
        _ => "text",
    }
}

/// Concurrency limit for a category at a given input size. Heavy
/// recognizers always serialize (one speech session at a time);
/// everything else scales with size — lots of small images are free
/// on a modern laptop, while a multi-MB file gets the machine alone.
pub(crate) fn category_limit(category: &str, size_bytes: u64) -> usize {
    match category {
        "speech" => 1,
        "ocr" => {
            // Vision requests carry full-decode + model buffers:
            // big images serialize, mid-size pair up, small files
            // (the batch case) run 4-wide. File size is the proxy
            // we have at schedule time; decode caps (60MP) bound
            // the worst case behind it.
            if size_bytes >= 2_000_000 {
                1
            } else if size_bytes >= 500_000 {
                2
            } else {
                4
            }
        }
        "pdf" => {
            if size_bytes >= 2_000_000 {
                1
            } else {
                3
            }
        }
        "document" => {
            if size_bytes >= 5_000_000 {
                1
            } else {
                3
            }
        }
        "archive" => {
            if size_bytes >= 10_000_000 {
                1
            } else {
                3
            }
        }
        _ => {
            if size_bytes >= 10_000_000 {
                2
            } else {
                8
            }
        }
    }
}

/// Global running-job ceiling. Category caps already bound the
/// heavy kinds (and ~serial ML engines); this only stops a swarm
/// of light jobs from oversubscribing small machines. Scales a
/// little with core count so big machines can actually multicore
/// pure-CPU batches (text/document/archive parsing is embarrassingly
/// parallel across jobs).
fn max_total_running() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(8)
        // Floor of 2, not 8: on a 1-2 core machine eight concurrent
        // jobs only oversubscribe. Category caps still serialize the
        // heavy kinds, and the OCR test needs at least a pair.
        .clamp(2, 12)
}

/// Deferred job body run by a scheduler worker.
type QueuedWork = Box<
    dyn FnOnce(
            &AtomicBool,
            &Mutex<bool>,
            &std::sync::Condvar,
            &mut (dyn FnMut(JobEvent) + Send),
        ) -> Result<ConversionResult, String>
        + Send,
>;

/// (job_id, category, size_bytes, work) waiting for a free slot.
type QueuedJob = (u64, &'static str, u64, QueuedWork);

struct Scheduler {
    /// (job_id, category, size_bytes) for jobs currently executing.
    running: Vec<(u64, &'static str, u64)>,
    queue: std::collections::VecDeque<QueuedJob>,
}

static SCHEDULER: OnceLock<Mutex<Scheduler>> = OnceLock::new();

fn scheduler() -> &'static Mutex<Scheduler> {
    SCHEDULER.get_or_init(|| {
        Mutex::new(Scheduler {
            running: Vec::new(),
            queue: std::collections::VecDeque::new(),
        })
    })
}

/// Start queued jobs while category/total slots are free. Scan order is
/// FIFO per category but a blocked category (e.g. a big PDF) never
/// blocks eligible smaller jobs behind it.
fn dispatch_jobs() {
    loop {
        let (job, work) = {
            let mut sch = scheduler().lock().unwrap();
            if sch.running.len() >= max_total_running() {
                return;
            }
            let Some(pos) = sch.queue.iter().position(|(_, cat, size, _)| {
                let running_in_cat = sch.running.iter().filter(|(_, c, _)| c == cat).count();
                running_in_cat < category_limit(cat, *size)
            }) else {
                return;
            };
            let (id, cat, size, work) = sch.queue.remove(pos).unwrap();
            // The job may have been removed (cancel + forget) while it
            // sat in the queue: skip it instead of unwrapping a missing
            // entry while holding the scheduler lock, which would poison
            // every later dispatch.
            let Some(job) = jobs().lock().unwrap().get(&id).cloned() else {
                continue;
            };
            // Cancelled while queued: never start the work, just report
            // the terminal state the frontend is waiting for.
            if job.cancel.load(Ordering::Relaxed) {
                job.push(JobEvent::Cancelled);
                job.set_state(JobState::Cancelled);
                continue;
            }
            sch.running.push((id, cat, size));
            job.set_state(JobState::Running);
            (job, (id, work))
        };
        let (job_id, work) = work;
        std::thread::spawn(move || {
            let mut sink = |event: JobEvent| job.push(event);
            // A panicking converter must not wedge the scheduler:
            // containment lets the slot cleanup below still run, so a
            // bad file cannot leak its category slot and block every
            // later job of that kind.
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                work(&job.cancel, &job.paused, &job.pause_cv, &mut sink)
            }));
            match outcome {
                Err(_) => {
                    job.push(JobEvent::Failed {
                        error: "internal error during conversion".to_string(),
                    });
                    job.set_state(JobState::Failed);
                }
                Ok(Ok(result)) => {
                    if job.cancel.load(Ordering::Relaxed) {
                        job.push(JobEvent::Cancelled);
                        job.set_state(JobState::Cancelled);
                    } else {
                        *job.assets.lock().unwrap() = result.assets;
                        // Single delivery: the final Markdown travels only
                        // in the terminal snapshot's `output` field (poll
                        // response or EventBatch); `Completed` is just the
                        // marker that the job succeeded. The pre-enrichment
                        // `OutputDelta`s already streamed the preview.
                        *job.output.lock().unwrap() = Some(result.markdown);
                        job.push(JobEvent::Completed);
                        job.set_state(JobState::Succeeded);
                    }
                }
                Ok(Err(error)) => {
                    if job.cancel.load(Ordering::Relaxed) {
                        job.push(JobEvent::Cancelled);
                        job.set_state(JobState::Cancelled);
                    } else {
                        job.push(JobEvent::Failed { error });
                        job.set_state(JobState::Failed);
                    }
                }
            }
            {
                let mut sch = scheduler().lock().unwrap();
                sch.running.retain(|(id, _, _)| *id != job_id);
            }
            dispatch_jobs();
        });
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct FolderFileResult {
    /// Path relative to the input root.
    pub input: String,
    /// Path relative to the output root (empty when failed/skipped).
    pub output: String,
    pub ok: bool,
    pub error: Option<String>,
    pub assets: usize,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct FolderReport {
    pub converted: Vec<FolderFileResult>,
    pub failed: Vec<FolderFileResult>,
    pub skipped: usize,
    /// Relative paths of skipped (unsupported) inputs, for GUIs that
    /// want to show them as placeholder rows instead of hiding them.
    pub skipped_files: Vec<String>,
}

impl FolderReport {
    pub fn summary(&self) -> String {
        let mut s = format!(
            "Converted {} file(s), {} failed, {} skipped.\n",
            self.converted.len(),
            self.failed.len(),
            self.skipped
        );
        for f in &self.converted {
            s.push_str(&format!(
                "OK {} -> {} ({} asset(s))\n",
                f.input, f.output, f.assets
            ));
        }
        for f in &self.failed {
            s.push_str(&format!(
                "FAIL {}: {}\n",
                f.input,
                f.error.as_deref().unwrap_or("error")
            ));
        }
        for rel in &self.skipped_files {
            s.push_str(&format!("SKIP {rel}\n"));
        }
        s
    }
}

struct JobInner {
    /// Scheduler-assigned id; lets producers address the event dispatcher
    /// without looking the job up in the map.
    id: u64,
    /// When this job was created: the base for the first milestone's
    /// duration.
    started: Instant,
    state: Mutex<JobState>,
    /// Derived phase/engine/status snapshot for the ABI and frontends.
    /// Updated on every push and state change; always cloned out, never
    /// borrowed past the callback (see `ffi::deliver_batch`).
    view: Mutex<JobView>,
    events: Mutex<VecDeque<JobEvent>>,
    /// Signaled on every push/state change so `poll_events_wait`
    /// can sleep in the core instead of frontends busy-polling.
    events_cv: std::sync::Condvar,
    /// Push-sink buffer (see `events`). Empty and untouched unless a
    /// sink is registered; producers only append here, the dispatcher
    /// thread delivers.
    pending: Mutex<events::PendingEvents>,
    output: Mutex<Option<String>>,
    assets: Mutex<Vec<Asset>>,
    cancel: AtomicBool,
    /// True pause for checkpointable work (PDF pages, archive entries):
    /// the worker parks on `pause_cv` between units and resumes exactly
    /// where it stopped. Folder conversions also honor it between files,
    /// though a folder's own FileClass is not checkpointable - frontends
    /// pause a folder by cascading to its children. Non-checkpointable
    /// converters ignore it; frontends label those Stop/Restart.
    paused: Mutex<bool>,
    pause_cv: std::sync::Condvar,
}

/// Hard cap on retained events per job. Progress events coalesce and
/// are the only events ever dropped; output deltas merge into their
/// predecessor (frontends append them anyway) and terminal events are
/// always kept, so the cap never loses text.
const MAX_EVENTS_PER_JOB: usize = 1024;
/// Above this many retained jobs, fully-consumed finished jobs are
/// pruned when a new job starts (see `prune_finished_jobs`).
const MAX_RETAINED_JOBS: usize = 512;

impl JobInner {
    fn push(&self, mut event: JobEvent) {
        let now = Instant::now();
        {
            let mut view = self.view.lock().unwrap();
            // An Engine event reports the time since the previous
            // milestone of this same job (the first one counts from the
            // job's creation). Streaming speech emits at start, so it is
            // naturally ~0; OCR-style passes emit at completion.
            let since = view.last_milestone.unwrap_or(self.started);
            if let JobEvent::Engine { duration_ms, .. } = &mut event {
                *duration_ms = u32::try_from(now.saturating_duration_since(since).as_millis())
                    .unwrap_or(u32::MAX);
            }
            let is_milestone = matches!(
                &event,
                JobEvent::Progress { .. } | JobEvent::Engine { .. } | JobEvent::OutputDelta { .. }
            );
            view.apply(&event);
            if is_milestone {
                view.last_milestone = Some(now);
            }
        }
        // Clone only when a push sink is registered: polling frontends
        // never pay for the second copy.
        let for_sink = events::sink_active().then(|| event.clone());
        let mut queue = self.events.lock().unwrap();
        queue.push_back(event);
        // Bound the retained queue without losing payload: first drop
        // the oldest Progress events, then merge adjacent text deltas
        // (frontends append them, so the merged event is equivalent).
        // Terminal events are never touched.
        while queue.len() > MAX_EVENTS_PER_JOB {
            if let Some(pos) = queue
                .iter()
                .position(|e| matches!(e, JobEvent::Progress { .. }))
            {
                queue.remove(pos);
                continue;
            }
            let merge_at = (0..queue.len().saturating_sub(1)).find(|&i| {
                matches!(
                    (&queue[i], &queue[i + 1]),
                    (JobEvent::OutputDelta { .. }, JobEvent::OutputDelta { .. })
                )
            });
            match merge_at {
                Some(pos) => {
                    let second = queue.remove(pos + 1).unwrap();
                    if let (
                        Some(JobEvent::OutputDelta { text: first }),
                        JobEvent::OutputDelta { text },
                    ) = (queue.get_mut(pos), second)
                    {
                        first.push_str(&text);
                    }
                }
                None => break,
            }
        }
        // Notify while holding the events lock: poll_events_wait checks
        // emptiness under the same lock, so the wake-up cannot be lost.
        self.events_cv.notify_all();
        drop(queue);
        // The sink never runs on this thread: enqueue only, the
        // dispatcher owns delivery (and the host callback).
        if let Some(event) = for_sink {
            events::enqueue(self, event);
        }
    }
    fn set_state(&self, state: JobState) {
        *self.state.lock().unwrap() = state;
        self.view.lock().unwrap().set_state(state);
        // Take the events lock for the notification: a waiter that saw
        // an empty queue is between check and wait unless it holds this
        // lock, so notifying under it closes that window.
        {
            let _events = self.events.lock().unwrap();
            self.events_cv.notify_all();
        }
        // Called under the scheduler lock: buffers + messages only,
        // never waits for the host.
        events::state_changed(self, state);
    }
}

static JOBS: OnceLock<Mutex<HashMap<u64, Arc<JobInner>>>> = OnceLock::new();
static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

fn jobs() -> &'static Mutex<HashMap<u64, Arc<JobInner>>> {
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether a job's terminal snapshot has already been handed to a
/// caller and nothing else is retained (safe to drop from the map).
fn job_fully_consumed(job: &JobInner) -> bool {
    // Sequential guards (each released before the next lock) keep the
    // lock order unambiguous with set_state/poll_events.
    let terminal = matches!(
        *job.state.lock().unwrap(),
        JobState::Succeeded | JobState::Failed | JobState::Cancelled
    );
    if !terminal {
        return false;
    }
    let events_empty = job.events.lock().unwrap().is_empty();
    let output_taken = job.output.lock().unwrap().is_none();
    let assets_taken = job.assets.lock().unwrap().is_empty();
    events_empty && output_taken && assets_taken
}

/// Drop finished jobs whose terminal snapshot has already been
/// collected (events drained, output/assets taken). Frontends that poll after
/// the terminal state keep their job until they do this, so removal is
/// never forced underneath them. Returns the number pruned.
pub fn prune_finished_jobs() -> usize {
    let mut map = jobs().lock().unwrap();
    let before = map.len();
    map.retain(|_, job| !job_fully_consumed(job));
    before - map.len()
}

/// Convert a file synchronously (Markdown only; assets discarded).
pub fn convert_sync(
    path: &Path,
    cancel: &AtomicBool,
    on_event: &mut (dyn FnMut(JobEvent) + Send),
) -> Result<String, String> {
    Ok(convert_sync_full(path, cancel, on_event)?.markdown)
}

/// Convert a file synchronously, keeping extracted assets.
pub fn convert_sync_full(
    path: &Path,
    cancel: &AtomicBool,
    on_event: &mut (dyn FnMut(JobEvent) + Send),
) -> Result<ConversionResult, String> {
    let paused = Mutex::new(false);
    let pause_cv = std::sync::Condvar::new();
    convert::convert_path(path, cancel, &paused, &pause_cv, on_event, "assets")
}

/// Convert in-memory bytes under a virtual file name (extension drives
/// dispatch). Used by frontends that own file content in a sandbox
/// (Android SAF streams, iOS copied files, CLI stdin).
pub fn convert_bytes(
    name: &str,
    bytes: &[u8],
    cancel: &AtomicBool,
    on_event: &mut (dyn FnMut(JobEvent) + Send),
) -> Result<String, String> {
    Ok(convert_bytes_full(name, bytes, cancel, on_event)?.markdown)
}

pub fn convert_bytes_full(
    name: &str,
    bytes: &[u8],
    cancel: &AtomicBool,
    on_event: &mut (dyn FnMut(JobEvent) + Send),
) -> Result<ConversionResult, String> {
    let paused = Mutex::new(false);
    let pause_cv = std::sync::Condvar::new();
    convert_bytes_full_with_prefix(name, bytes, cancel, &paused, &pause_cv, on_event, "assets")
}

pub fn convert_bytes_full_with_prefix(
    name: &str,
    bytes: &[u8],
    cancel: &AtomicBool,
    paused: &Mutex<bool>,
    pause_cv: &std::sync::Condvar,
    on_event: &mut (dyn FnMut(JobEvent) + Send),
    asset_prefix: &str,
) -> Result<ConversionResult, String> {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    // Keep the original basename in the temp name: nested dispatch
    // (e.g. .gz → inner .md) recovers the inner extension from it.
    let base: String = name
        .rsplit('/')
        .next()
        .unwrap_or("file")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let tmp = std::env::temp_dir().join(format!(
        "markdownify-{}-{}-{}",
        std::process::id(),
        NEXT_JOB.fetch_add(1, Ordering::SeqCst),
        if base.is_empty() {
            format!("file.{ext}")
        } else {
            base
        }
    ));
    // RAII before the write: a failed write (partial file) or a
    // panicking converter must not leave the temp file behind.
    let _tmp_guard = convert::TempPath::from_file(tmp.clone());
    std::fs::write(&tmp, bytes).map_err(|e| format!("temp write failed: {e}"))?;
    convert::convert_path(&tmp, cancel, paused, pause_cv, on_event, asset_prefix)
}

fn spawn_job<F>(category: &'static str, size_bytes: u64, work: F) -> u64
where
    F: FnOnce(
            &AtomicBool,
            &Mutex<bool>,
            &std::sync::Condvar,
            &mut (dyn FnMut(JobEvent) + Send),
        ) -> Result<ConversionResult, String>
        + Send
        + 'static,
{
    let id = NEXT_JOB.fetch_add(1, Ordering::SeqCst);
    // Keep the retained-job map bounded: prune only jobs whose terminal
    // snapshot has already been collected. If everything is live, the map
    // may exceed the cap temporarily (never evict a running job).
    let over_cap = { jobs().lock().unwrap().len() >= MAX_RETAINED_JOBS };
    if over_cap {
        prune_finished_jobs();
    }
    let job = Arc::new(JobInner {
        id,
        started: Instant::now(),
        state: Mutex::new(JobState::Queued),
        view: Mutex::new(JobView::default()),
        events: Mutex::new(VecDeque::new()),
        events_cv: std::sync::Condvar::new(),
        pending: Mutex::new(events::PendingEvents::default()),
        output: Mutex::new(None),
        assets: Mutex::new(Vec::new()),
        cancel: AtomicBool::new(false),
        paused: Mutex::new(false),
        pause_cv: std::sync::Condvar::new(),
    });
    jobs().lock().unwrap().insert(id, job.clone());
    // Announce the initial Queued state: a sink registered before the job
    // started must see it as a state-only batch. No-op without a sink.
    events::state_changed(&job, JobState::Queued);
    scheduler()
        .lock()
        .unwrap()
        .queue
        .push_back((id, category, size_bytes, Box::new(work)));
    dispatch_jobs();
    id
}

/// Start a single-file conversion on a worker thread; returns immediately.
pub fn start_conversion(path: impl Into<PathBuf>) -> u64 {
    let path = path.into();
    let category = category_for_path(&path);
    let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    spawn_job(
        category,
        size_bytes,
        move |cancel, paused, pause_cv, sink| {
            convert::convert_path(&path, cancel, paused, pause_cv, sink, "assets")
        },
    )
}

/// Start a folder conversion on a worker thread; returns immediately.
/// Writes `<output>/<relative>.md` per supported input file, with assets
/// under `<output>/<relative-dir>/<stem>.assets/`.
pub fn start_folder_conversion(input: impl Into<PathBuf>, output: impl Into<PathBuf>) -> u64 {
    let (input, output) = (input.into(), output.into());
    spawn_job("document", 0, move |cancel, paused, pause_cv, sink| {
        let report = convert_folder(&input, &output, cancel, paused, pause_cv, sink)?;
        Ok(ConversionResult {
            markdown: report.summary(),
            assets: Vec::new(),
        })
    })
}

/// Synchronous folder conversion (see `start_folder_conversion`).
pub fn convert_folder_sync(input: &Path, output: &Path) -> Result<FolderReport, String> {
    let cancel = AtomicBool::new(false);
    let paused = Mutex::new(false);
    let pause_cv = std::sync::Condvar::new();
    let mut sink = |_e: JobEvent| {};
    convert_folder(input, output, &cancel, &paused, &pause_cv, &mut sink)
}

/// Folder mode converts files directly (`thread::scope`) instead of
/// going through the job scheduler, so this gate applies the scheduler's
/// `category_limit` per category across the worker pool (otherwise four
/// workers could run four big PDFs/OCRs at once). It deliberately does
/// not model the global total: the pool is small (≤4) and the folder job
/// itself already holds a scheduler slot.
struct CategoryGate {
    active: Mutex<HashMap<&'static str, usize>>,
    cv: std::sync::Condvar,
}

struct CategoryPermit<'a> {
    gate: &'a CategoryGate,
    category: &'static str,
}

impl CategoryGate {
    fn new() -> Self {
        Self {
            active: Mutex::new(HashMap::new()),
            cv: std::sync::Condvar::new(),
        }
    }

    fn acquire(
        &self,
        category: &'static str,
        size: u64,
        cancel: &AtomicBool,
    ) -> Option<CategoryPermit<'_>> {
        let limit = category_limit(category, size).max(1);
        let mut active = self.active.lock().unwrap();
        loop {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let running = active.get(category).copied().unwrap_or(0);
            if running < limit {
                *active.entry(category).or_insert(0) += 1;
                return Some(CategoryPermit {
                    gate: self,
                    category,
                });
            }
            let (guard, _) = self
                .cv
                .wait_timeout(active, std::time::Duration::from_millis(200))
                .unwrap();
            active = guard;
        }
    }
}

impl Drop for CategoryPermit<'_> {
    fn drop(&mut self) {
        let mut active = self.gate.active.lock().unwrap();
        if let Some(running) = active.get_mut(self.category) {
            *running = running.saturating_sub(1);
        }
        self.gate.cv.notify_all();
    }
}

pub fn convert_folder(
    input: &Path,
    output: &Path,
    cancel: &AtomicBool,
    paused: &Mutex<bool>,
    pause_cv: &std::sync::Condvar,
    on_event: &mut (dyn FnMut(JobEvent) + Send),
) -> Result<FolderReport, String> {
    if !input.is_dir() {
        return Err(format!("Input is not a directory: {}", input.display()));
    }
    std::fs::create_dir_all(output)
        .map_err(|e| format!("Cannot create output {}: {e}", output.display()))?;

    let mut files: Vec<PathBuf> = Vec::new();
    collect_files(input, &mut files);
    files.sort();
    let total = files.len().max(1);

    // Parallel folder conversion: up to 4 workers pull files by
    // index. Indices preserve report order; event emission is
    // serialized behind a lock (the sink is &mut, not Sync).
    // Speech-category files additionally serialize through a gate:
    // the speech engines hold one session/process-wide active
    // analyzer, so two concurrent transcriptions would corrupt
    // each other (same constraint as the job scheduler's speech=1).
    enum Outcome {
        Converted(FolderFileResult),
        Failed(FolderFileResult),
        Skipped(String),
    }
    struct SinkWrap(*mut (dyn FnMut(JobEvent) + Send));
    unsafe impl Send for SinkWrap {}
    unsafe impl Sync for SinkWrap {}
    // SAFETY: pointer used only inside thread::scope below, while
    // `on_event` is alive; every call serialized by sink_lock.
    let sink_ptr = SinkWrap(unsafe {
        std::mem::transmute::<
            *mut (dyn FnMut(JobEvent) + Send),
            *mut (dyn FnMut(JobEvent) + Send + 'static),
        >(on_event as *mut (dyn FnMut(JobEvent) + Send))
    });
    let sink_ref = &sink_ptr;
    let sink_lock = Mutex::new(());
    let outcomes: Vec<Mutex<Option<Outcome>>> = files.iter().map(|_| Mutex::new(None)).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::atomic::AtomicUsize::new(0);
    let category_gate = CategoryGate::new();
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(4)
        .min(files.len().max(1));

    let run_one = |file: &Path| -> Outcome {
        convert::wait_if_paused(cancel, paused, pause_cv);
        let rel = file.strip_prefix(input).unwrap_or(file).to_path_buf();
        let rel_str = rel.display().to_string();
        {
            let _g = sink_lock.lock().unwrap();
            let sink = unsafe { &mut *sink_ref.0 };
            sink(JobEvent::Progress {
                percent: Some(
                    100.0 * (done.load(std::sync::atomic::Ordering::Relaxed) as f32 / total as f32),
                ),
                message: format!("Converting {rel_str}"),
            });
        }
        if !convert::is_supported(file) {
            return Outcome::Skipped(rel_str);
        }
        let stem = rel
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("output")
            .to_string();
        let rel_dir = rel.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let mut out_rel = rel_dir.clone();
        out_rel.push(format!("{stem}.md"));
        let out_path = output.join(&out_rel);
        let asset_prefix = format!("{stem}.assets");

        // Same category/size limits as the scheduler (speech still
        // serializes to one, big PDFs/OCR to one, small files run wide).
        let category = category_for_path(file);
        let size = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
        let Some(_permit) = category_gate.acquire(category, size, cancel) else {
            return Outcome::Skipped(rel_str);
        };
        let result = {
            // A panicking converter must fail this file, not the
            // whole folder job (same containment as the scheduler).
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut sink2 = |_e: JobEvent| {};
                convert::convert_path(file, cancel, paused, pause_cv, &mut sink2, &asset_prefix)
            })) {
                Ok(r) => r,
                Err(_) => Err("internal error during conversion".to_string()),
            }
        };
        match result {
            Ok(result) => {
                let write_result = (|| -> Result<usize, String> {
                    if let Some(parent) = out_path.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    std::fs::write(&out_path, &result.markdown).map_err(|e| e.to_string())?;
                    if !result.assets.is_empty() {
                        let assets_dir = output.join(&rel_dir).join(&asset_prefix);
                        std::fs::create_dir_all(&assets_dir).map_err(|e| e.to_string())?;
                        for asset in &result.assets {
                            let dest = assets_dir.join(&asset.name);
                            if let Some(parent) = dest.parent() {
                                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                            }
                            std::fs::write(&dest, &asset.data).map_err(|e| e.to_string())?;
                        }
                    }
                    Ok(result.assets.len())
                })();
                match write_result {
                    Ok(asset_count) => Outcome::Converted(FolderFileResult {
                        input: rel_str,
                        output: out_rel.display().to_string(),
                        ok: true,
                        error: None,
                        assets: asset_count,
                    }),
                    Err(e) => Outcome::Failed(FolderFileResult {
                        input: rel_str,
                        output: String::new(),
                        ok: false,
                        error: Some(e),
                        assets: 0,
                    }),
                }
            }
            Err(e) => Outcome::Failed(FolderFileResult {
                input: rel_str,
                output: String::new(),
                ok: false,
                error: Some(e),
                assets: 0,
            }),
        }
    };

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if i >= files.len() {
                    break;
                }
                let outcome = run_one(&files[i]);
                *outcomes[i].lock().unwrap() = Some(outcome);
                done.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            });
        }
    });
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err("cancelled".to_string());
    }

    let mut report = FolderReport::default();
    for slot in &outcomes {
        match slot.lock().unwrap().take() {
            Some(Outcome::Converted(r)) => report.converted.push(r),
            Some(Outcome::Failed(r)) => report.failed.push(r),
            Some(Outcome::Skipped(rel)) => {
                report.skipped += 1;
                report.skipped_files.push(rel);
            }
            None => {}
        }
    }
    on_event(JobEvent::Progress {
        percent: Some(100.0),
        message: "Done".to_string(),
    });
    Ok(report)
}

/// Iterative directory walk. Canonical paths are visited at most once,
/// so symlink cycles (a link back to an ancestor, or to `/`) terminate
/// instead of recursing forever, while legitimate symlinked inputs
/// still convert.
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut stack = vec![dir.to_path_buf()];
    let mut visited: HashSet<PathBuf> = HashSet::new();
    while let Some(current) = stack.pop() {
        // canonicalize resolves symlinks; fall back to the raw path
        // when it fails (permissions, vanished entry).
        let key = current.canonicalize().unwrap_or_else(|_| current.clone());
        if !visited.insert(key) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // metadata() follows links: a link to a file is a file, a
            // link to a directory is queued and then deduped above.
            match std::fs::metadata(&path) {
                Ok(meta) if meta.is_dir() => stack.push(path),
                Ok(meta) if meta.is_file() => out.push(path),
                _ => {}
            }
        }
    }
}

/// Snapshot returned by [`poll_events`] and [`poll_events_wait`]:
/// state, drained events, final output, and extracted assets.
type PollSnapshot = (JobState, Vec<JobEvent>, Option<String>, Vec<Asset>);

/// Drain pending events and snapshot state/output/assets for a job.
pub fn poll_events(job_id: u64) -> Option<PollSnapshot> {
    let job = jobs().lock().unwrap().get(&job_id)?.clone();
    let state = *job.state.lock().unwrap();
    let events: Vec<JobEvent> = job.events.lock().unwrap().drain(..).collect();
    // On the first terminal snapshot, take (not clone) both output
    // and assets: the caller now owns the markdown, and core RAM
    // drops the duplicate instead of retaining one copy per job in
    // the map forever. State itself stays queryable afterwards.
    let terminal = matches!(
        state,
        JobState::Succeeded | JobState::Failed | JobState::Cancelled
    );
    let output = if terminal {
        job.output.lock().unwrap().take()
    } else {
        None
    };
    let assets = match state {
        JobState::Succeeded | JobState::Failed | JobState::Cancelled => {
            std::mem::take(&mut *job.assets.lock().unwrap())
        }
        _ => Vec::new(),
    };
    Some((state, events, output, assets))
}

/// Blocking variant of `poll_events`: sleeps on the job's condvar
/// until events are available, the job reaches a terminal state,
/// cancellation is requested, or `timeout` elapses — then drains
/// exactly like `poll_events`.
/// This is the completion-queue pattern frontends should prefer:
/// near-zero latency on the first event, zero wakeups while idle,
/// and no callbacks into foreign runtimes from worker threads
/// (the caller blocks its own detached thread, never a UI thread).
/// Jitter is unnecessary: waiters wake on events, not on timers.
pub fn poll_events_wait(job_id: u64, timeout: std::time::Duration) -> Option<PollSnapshot> {
    let job = jobs().lock().unwrap().get(&job_id)?.clone();
    let deadline = std::time::Instant::now() + timeout;
    let mut guard = job.events.lock().unwrap();
    loop {
        if !guard.is_empty() {
            break;
        }
        // Cancelled (or forgotten) jobs may never reach a terminal state
        // through a worker, so stop waiting as soon as cancel is set.
        if job.cancel.load(Ordering::Relaxed) {
            break;
        }
        let terminal = matches!(
            *job.state.lock().unwrap(),
            JobState::Succeeded | JobState::Failed | JobState::Cancelled
        );
        if terminal {
            break;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        let (g, _) = job.events_cv.wait_timeout(guard, deadline - now).unwrap();
        guard = g;
    }
    drop(guard);
    poll_events(job_id)
}

pub fn cancel_conversion(job_id: u64) -> bool {
    match jobs().lock().unwrap().get(&job_id) {
        Some(job) => {
            job.cancel.store(true, Ordering::Relaxed);
            // Wake any thread blocked in poll_events_wait so frontends
            // can block indefinitely instead of timeout-polling: they
            // re-check state/cancellation the moment cancel lands.
            // Notify under the events lock so a waiter between its
            // empty check and its wait cannot miss this wake-up.
            let _events = job.events.lock().unwrap();
            job.events_cv.notify_all();
            true
        }
        None => false,
    }
}

/// Forget a finished/removed job entirely: drops its retained
/// output from the core map so long GUI sessions don't accumulate
/// one markdown copy per conversion forever.
pub fn forget_conversion(job_id: u64) -> bool {
    // Purge the queued dispatch first: dispatch_jobs holds the
    // scheduler lock while looking the job up, so taking the jobs
    // lock before the scheduler lock here would deadlock. The lock
    // is released before the jobs map is touched.
    scheduler()
        .lock()
        .unwrap()
        .queue
        .retain(|(id, _, _, _)| *id != job_id);
    let job = jobs().lock().unwrap().remove(&job_id);
    if let Some(job) = &job {
        // Nothing can resume or cancel this job once it is out of the
        // map: a paused worker would park forever holding its buffers
        // and scheduler slot. Cancel and unpause so it winds down, and
        // wake both waiters (pause loop and poll_events_wait).
        job.cancel.store(true, Ordering::Relaxed);
        *job.paused.lock().unwrap() = false;
        job.pause_cv.notify_all();
        // Notify under the events lock so a waiter blocked in
        // poll_events_wait cannot miss the wake-up.
        let _events = job.events.lock().unwrap();
        job.events_cv.notify_all();
    }
    job.is_some()
}

/// Park a checkpointable job between units (PDF pages, archive
/// entries; folders honor it between files). Other converters ignore
/// the flag.
pub fn pause_conversion(job_id: u64) -> bool {
    match jobs().lock().unwrap().get(&job_id) {
        Some(job) => {
            *job.paused.lock().unwrap() = true;
            true
        }
        None => false,
    }
}

/// Resume a parked job exactly where it stopped.
pub fn resume_conversion(job_id: u64) -> bool {
    match jobs().lock().unwrap().get(&job_id) {
        Some(job) => {
            *job.paused.lock().unwrap() = false;
            job.pause_cv.notify_all();
            true
        }
        None => false,
    }
}

// ---- User-facing engine / format switches (Settings UI + CLI) ----
//
// Tags are parsed once at this boundary into the typed enums in
// `modes`; everything below reads typed modes, never magic numbers.

static CATEGORY_FLAGS: modes::CategoryFlags = modes::CategoryFlags::new();

pub fn set_category_enabled(category: &str, enabled: bool) -> bool {
    match modes::Category::from_tag(category) {
        Some(category) => {
            CATEGORY_FLAGS.set(category, enabled);
            true
        }
        None => false,
    }
}

pub(crate) fn category_enabled(category: &str) -> bool {
    // Unknown categories fall back to the data category.
    let category = modes::Category::from_tag(category).unwrap_or(modes::Category::Data);
    CATEGORY_FLAGS.get(category)
}

pub(crate) fn category_label(category: &str) -> &'static str {
    modes::Category::from_tag(category)
        .unwrap_or(modes::Category::Data)
        .label()
}

static ENRICHMENT_FLAGS: modes::EnrichmentFlags = modes::EnrichmentFlags::new();

pub fn set_format_enrichment(format: &str, enabled: bool) -> bool {
    match modes::EnrichmentFormat::from_tag(format) {
        Some(format) => {
            ENRICHMENT_FLAGS.set(format, enabled);
            true
        }
        None => false,
    }
}

pub(crate) fn enrichment_enabled_for(ext: &str) -> bool {
    match modes::EnrichmentFormat::for_extension(ext) {
        Some(format) => ENRICHMENT_FLAGS.get(format),
        None => false,
    }
}

// OCR engine selection (see `modes::OcrEngineMode`).
static OCR_ENGINE_MODE: modes::AtomicMode<modes::OcrEngineMode> = modes::AtomicMode::new();

pub fn set_ocr_engine(mode: &str) -> bool {
    match modes::parse::<modes::OcrEngineMode>(mode) {
        Some(mode) => {
            OCR_ENGINE_MODE.set(mode);
            true
        }
        None => false,
    }
}

// Speech engine selection (see `modes::SpeechEngineMode`).
static SPEECH_ENGINE_MODE: modes::AtomicMode<modes::SpeechEngineMode> = modes::AtomicMode::new();

pub fn set_speech_engine(mode: &str) -> bool {
    match modes::parse::<modes::SpeechEngineMode>(mode) {
        Some(mode) => {
            SPEECH_ENGINE_MODE.set(mode);
            true
        }
        None => false,
    }
}

/// Only the Apple speech engines consult this; the same cfg on the
/// getter keeps non-Apple builds from warning it as dead code while
/// `set_speech_engine` (and the slot) stay available everywhere.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) fn speech_engine_mode() -> modes::SpeechEngineMode {
    SPEECH_ENGINE_MODE.get()
}

pub(crate) fn ocr_engine_mode() -> modes::OcrEngineMode {
    OCR_ENGINE_MODE.get()
}

// --- System-parser engine switches (mirrored in GUI Settings + CLI) ---
// Kinds: richtext (AppKit/Contacts vs pure-Rust parsers), pdf (PDFKit
// scanned-page OCR vs text-layer only), video (embedded captions
// first vs always transcribe), detect (magic+UTType routing vs
// extension only). Defaults prefer the system API where it is
// strictly better; the Rust path is always the fallback.
static RICH_TEXT_ENGINE: modes::AtomicMode<modes::RichTextEngine> = modes::AtomicMode::new();
static PDF_PARSER_ENGINE: modes::AtomicMode<modes::PdfParserEngine> = modes::AtomicMode::new();
static VIDEO_PARSER_ENGINE: modes::AtomicMode<modes::VideoParserEngine> = modes::AtomicMode::new();
static DETECT_ENGINE: modes::AtomicMode<modes::DetectEngine> = modes::AtomicMode::new();
static UNKNOWN_ENGINE: modes::AtomicMode<modes::UnknownEngine> = modes::AtomicMode::new();

pub fn set_parser_engine(kind: &str, mode: &str) -> bool {
    fn apply<M: modes::Mode>(slot: &modes::AtomicMode<M>, mode: &str) -> bool {
        match modes::parse::<M>(mode) {
            Some(mode) => {
                slot.set(mode);
                true
            }
            None => false,
        }
    }
    match kind {
        "richtext" => apply(&RICH_TEXT_ENGINE, mode),
        "pdf" => apply(&PDF_PARSER_ENGINE, mode),
        "video" => apply(&VIDEO_PARSER_ENGINE, mode),
        "detect" => apply(&DETECT_ENGINE, mode),
        "unknown" => apply(&UNKNOWN_ENGINE, mode),
        _ => false,
    }
}

/// Apple-only readers (AppKit/Contacts) consult this; gated like its
/// call sites so other targets don't warn it as dead code.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) fn rich_text_native_enabled() -> bool {
    RICH_TEXT_ENGINE.get() == modes::RichTextEngine::Native
}

pub(crate) fn pdf_native_enabled() -> bool {
    PDF_PARSER_ENGINE.get() == modes::PdfParserEngine::Pdfkit
}

/// Only the Apple video path extracts embedded captions; gated like its
/// call site so other targets don't warn it as dead code.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) fn video_captions_first() -> bool {
    VIDEO_PARSER_ENGINE.get() == modes::VideoParserEngine::Captions
}

pub(crate) fn detect_enabled() -> bool {
    DETECT_ENGINE.get() == modes::DetectEngine::Auto
}

/// Spotlight text extraction exists only on Apple; gated like its call
/// site so other targets don't warn it as dead code.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) fn unknown_spotlight_enabled() -> bool {
    UNKNOWN_ENGINE.get() == modes::UnknownEngine::Spotlight
}

/// Product version, composed from the repo-root VERSION file and the
/// commit SHA by build.rs (`<base>-dev.<sha7>` in development builds).
/// Falls back to the crate version when VERSION is not available, e.g.
/// for a build consumed from crates.io.
pub fn version() -> &'static str {
    option_env!("MARKDOWNIFY_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// Newline-separated extensions the router accepts, derived from the
/// same table the dispatcher uses. Pickers build their UTType/filter
/// lists from this instead of keeping a drifting copy.
pub fn supported_extensions() -> String {
    convert::SUPPORTED_EXTENSIONS.join("\n")
}
