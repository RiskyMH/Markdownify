//! Push-based event delivery: an optional alternative to polling.
//!
//! `poll_events` / `poll_events_wait` stay the default (one drain loop
//! per job, uniform on every platform). A frontend that already owns an
//! event loop can instead register one sink and receive coalesced
//! [`EventBatch`]es for *every* job from a single dispatcher thread.
//!
//! Threading model:
//! - Exactly one core-owned dispatcher thread runs the host callback.
//!   `set_event_sink` spawns it (or replaces the previous one);
//!   `clear_event_sink` stops and joins it.
//! - Producers (`JobInner::push` / `set_state`, including the scheduler
//!   path that runs under the scheduler lock) only append to a per-job
//!   pending buffer and send a non-blocking message. They never call the
//!   sink, never wait for the host, and never hold a core lock while the
//!   callback runs.
//! - The callback runs on the dispatcher thread only, one batch at a
//!   time, never under a core lock.
//!
//! No mixing: once a sink is registered, polling a job whose events were
//! delivered to the sink is unsupported. The sink consumes the terminal
//! output snapshot (exactly like the first terminal `poll_events` would),
//! and a poller would then see the events but not the output. Pick one
//! delivery mode per job.

use crate::convert::Asset;
use crate::modes::JobPhase;
use crate::{JobEvent, JobInner, JobState, JobView};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// One coalesced delivery unit for a job. The C ABI maps it onto
/// `MdBatch` (see `ffi.rs`); `assets` never crosses the ABI but is
/// handed to in-process Rust sinks on the terminal batch.
#[derive(Clone, Debug)]
pub struct EventBatch {
    pub job_id: u64,
    pub state: JobState,
    pub events: Vec<JobEvent>,
    pub output: Option<String>,
    pub assets: Vec<Asset>,
    /// Phase/engine/status snapshot at delivery time (the core's
    /// interpretation, never re-derived by a frontend).
    pub view: JobView,
    /// Byte copies of `view.engine_label` / `view.status_detail`. The C
    /// ABI points `MdBatch` at these, so host strings stay valid for the
    /// whole callback and never borrow from a `JobInner` mutex.
    pub engine_label: Vec<u8>,
    pub status_detail: Vec<u8>,
    /// Word count of the terminal Markdown (0 for non-terminal batches).
    pub word_count: u32,
}

/// Hard cap on buffered `Progress` events per job. Progress is the only
/// event kind we ever drop: text deltas are merged and terminal events
/// are always kept, so the cap can never lose output.
const MAX_PENDING_PROGRESS: usize = 256;

/// Short coalescing window. A job's pending events are flushed as one
/// batch after this quiet period, so a transcription streaming hundreds
/// of segments per second becomes a handful of callbacks instead of one
/// callback per segment. Terminal batches bypass the window.
const COALESCE_WINDOW: Duration = Duration::from_millis(8);

type SinkFn = Box<dyn FnMut(EventBatch) + Send + 'static>;

enum Msg {
    /// A job has something to deliver (events and/or a state change).
    /// `terminal` lets the dispatcher bypass the coalescing window.
    Job { id: u64, terminal: bool },
    /// Ask the dispatcher to exit; `clear_event_sink` joins it.
    Stop,
}

struct Dispatcher {
    tx: Sender<Msg>,
    thread: JoinHandle<()>,
}

static DISPATCHER: Mutex<Option<Dispatcher>> = Mutex::new(None);

/// Cheap fast-path flag so producers skip the pending buffer (and a
/// channel send) entirely when no frontend asked for push delivery.
static SINK_ACTIVE: AtomicBool = AtomicBool::new(false);

pub(crate) fn sink_active() -> bool {
    SINK_ACTIVE.load(Ordering::SeqCst)
}

/// Per-job buffer between producers and the dispatcher. Lives on
/// `JobInner`, so `forget_conversion` drops it with the job and queued
/// dispatcher messages for that id simply find nothing to flush.
#[derive(Default)]
pub(crate) struct PendingEvents {
    events: Vec<JobEvent>,
    /// Phase/engine view of the buffered stream: classifies volatile
    /// transcription updates without message-text heuristics.
    view: JobView,
    /// First buffered event that belongs to the current engine. Volatile
    /// partials only coalesce with events at or after this index, so an
    /// earlier milestone (e.g. "Opening .mp3") is never mistaken for a
    /// partial just because the phase later became Speech.
    volatile_start: usize,
    /// A batch is owed even when `events` is empty (state-only change).
    dirty: bool,
    /// A terminal event is currently buffered: flush immediately.
    has_terminal: bool,
    /// A terminal event has been buffered. `set_state` runs after the
    /// terminal push, so this suppresses a duplicate state-only batch
    /// for the same terminal state. Never reset by a flush.
    terminal_sent: bool,
}

fn is_terminal(event: &JobEvent) -> bool {
    matches!(
        event,
        JobEvent::Completed | JobEvent::Failed { .. } | JobEvent::Cancelled
    )
}

fn is_terminal_state(state: JobState) -> bool {
    matches!(
        state,
        JobState::Succeeded | JobState::Failed | JobState::Cancelled
    )
}

/// Repeated status of a live operation (partial transcription text).
/// Only the newest value matters, so it is replaced instead of queued.
/// Classified from the phase the core derived from `Engine` events, never
/// from the message text: a bare (percent-less) partial while a speech or
/// captions engine owns the stream is volatile.
fn is_volatile_progress(event: &JobEvent, phase: JobPhase) -> bool {
    matches!(event, JobEvent::Progress { percent: None, .. })
        && matches!(phase, JobPhase::Speech | JobPhase::Captions)
}

impl PendingEvents {
    fn push(&mut self, event: JobEvent) {
        let volatile = is_volatile_progress(&event, self.view.phase);
        self.view.apply(&event);
        match event {
            JobEvent::OutputDelta { text } => {
                // One delta per batch: frontends append the text anyway,
                // so concatenating here saves them thousands of calls.
                if let Some(pos) = self
                    .events
                    .iter()
                    .position(|e| matches!(e, JobEvent::OutputDelta { .. }))
                {
                    if let JobEvent::OutputDelta { text: existing } = &mut self.events[pos] {
                        existing.push_str(&text);
                    }
                } else {
                    self.events.push(JobEvent::OutputDelta { text });
                }
            }
            JobEvent::Progress { .. } => {
                if volatile {
                    let start = self.volatile_start.min(self.events.len());
                    match self.events[start..]
                        .iter_mut()
                        .rev()
                        .find(|e| matches!(e, JobEvent::Progress { percent: None, .. }))
                    {
                        Some(slot) => *slot = event,
                        None => self.events.push(event),
                    }
                } else {
                    self.events.push(event);
                }
                self.cap_progress();
            }
            JobEvent::Engine { .. } => {
                // A milestone, never coalesced or dropped: the view keeps
                // only the winning engine, the log keeps the history.
                self.events.push(event);
                // Volatile partials now belong to this engine.
                self.volatile_start = self.events.len();
            }
            terminal => {
                // Exactly one terminal event, always last: a cancel can
                // race a completion, and a frontend must not see two.
                self.events.retain(|e| !is_terminal(e));
                self.events.push(terminal);
                self.volatile_start = self.events.len();
                self.has_terminal = true;
                self.terminal_sent = true;
            }
        }
        self.dirty = true;
    }

    fn cap_progress(&mut self) {
        while self
            .events
            .iter()
            .filter(|e| matches!(e, JobEvent::Progress { .. }))
            .count()
            > MAX_PENDING_PROGRESS
        {
            let Some(pos) = self
                .events
                .iter()
                .position(|e| matches!(e, JobEvent::Progress { .. }))
            else {
                break;
            };
            self.events.remove(pos);
            if pos < self.volatile_start {
                self.volatile_start -= 1;
            }
        }
    }
}

/// Route one event to the sink buffer, if a sink is registered. Called
/// from producers; only buffers and messages, never delivers.
pub(crate) fn enqueue(job: &JobInner, event: JobEvent) {
    if !sink_active() {
        return;
    }
    let terminal = is_terminal(&event);
    job.pending.lock().unwrap().push(event);
    notify(job.id, terminal);
}

/// Announce a state change (queued/running/terminal) to the sink, if
/// one is registered. `set_state` runs under the scheduler lock, so this
/// must stay non-blocking: it only touches the pending buffer and an
/// unbounded channel.
pub(crate) fn state_changed(job: &JobInner, state: JobState) {
    if !sink_active() {
        return;
    }
    let mut pending = job.pending.lock().unwrap();
    if is_terminal_state(state) && pending.terminal_sent {
        // The terminal event is already buffered and carries this
        // state; a state-only repeat would deliver a second terminal.
        return;
    }
    pending.dirty = true;
    drop(pending);
    notify(job.id, false);
}

fn notify(id: u64, terminal: bool) {
    let guard = DISPATCHER.lock().unwrap();
    if let Some(dispatcher) = guard.as_ref() {
        // Unbounded channel: a producer never blocks on the host.
        let _ = dispatcher.tx.send(Msg::Job { id, terminal });
    }
}

/// Install a push sink. Replaces any existing sink (the previous
/// dispatcher is joined first, so its callback cannot still be in flight). Jobs that
/// already exist are woken so the new sink converges: buffered events are
/// delivered, finished jobs hand over their terminal snapshot (output
/// included), and running jobs report their current state.
pub fn set_event_sink(sink: Box<dyn FnMut(EventBatch) + Send + 'static>) {
    clear_event_sink();
    let (tx, rx) = std::sync::mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("md-event-dispatch".to_string())
        .spawn(move || dispatcher_loop(rx, sink))
        .expect("failed to spawn event dispatcher");
    *DISPATCHER.lock().unwrap() = Some(Dispatcher { tx, thread });
    SINK_ACTIVE.store(true, Ordering::SeqCst);

    let existing: Vec<Arc<JobInner>> = crate::jobs().lock().unwrap().values().cloned().collect();
    for job in existing {
        let state = *job.state.lock().unwrap();
        let terminal = is_terminal_state(state);
        if terminal {
            // No producer can append to a finished job, so it is safe
            // to adopt its poll queue: the sink and a poller would
            // otherwise each receive half of the terminal snapshot.
            let backlog: Vec<JobEvent> = job.events.lock().unwrap().drain(..).collect();
            let mut pending = job.pending.lock().unwrap();
            for event in backlog {
                pending.push(event);
            }
            pending.dirty = true;
        } else {
            let buffered = {
                let pending = job.pending.lock().unwrap();
                pending.dirty || !pending.events.is_empty()
            };
            if !buffered && state == JobState::Queued {
                continue;
            }
            job.pending.lock().unwrap().dirty = true;
        }
        notify(job.id, terminal);
    }
}

/// Remove the push sink. Blocks until the dispatcher has stopped and no
/// callback is in flight (the sink is owned by that thread and dropped
/// when it is joined). Safe to call from any thread except the callback
/// itself (no re-entrancy into any `md_*`/core function there).
pub fn clear_event_sink() {
    // Take the handle out before joining: producers lock the same mutex
    // to notify, and holding it across join would make them wait for a
    // thread that may need them to make progress.
    let dispatcher = DISPATCHER.lock().unwrap().take();
    SINK_ACTIVE.store(false, Ordering::SeqCst);
    if let Some(dispatcher) = dispatcher {
        let _ = dispatcher.tx.send(Msg::Stop);
        let _ = dispatcher.thread.join();
    }
}

fn dispatcher_loop(rx: Receiver<Msg>, mut sink: SinkFn) {
    // Jobs that accumulated events since their last delivery, in arrival
    // order. `queued` dedupes: a burst of messages for one job flushes it
    // once with everything buffered.
    let mut ready: VecDeque<u64> = VecDeque::new();
    let mut queued: HashSet<u64> = HashSet::new();
    let mut deadline: Option<Instant> = None;
    loop {
        let msg = match deadline {
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(at) => {
                let now = Instant::now();
                if now >= at {
                    flush_ready(&mut ready, &mut queued, &mut sink);
                    deadline = None;
                    continue;
                }
                rx.recv_timeout(at - now)
            }
        };
        match msg {
            Ok(Msg::Stop) => break,
            Ok(Msg::Job { id, terminal }) => {
                if queued.insert(id) {
                    ready.push_back(id);
                }
                // Terminal bypasses the window: a frontend waiting for
                // completion should not pay 8ms for coalescing.
                if terminal {
                    flush_job(id, &mut sink);
                }
                if deadline.is_none() {
                    deadline = Some(Instant::now() + COALESCE_WINDOW);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                flush_ready(&mut ready, &mut queued, &mut sink);
                deadline = None;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    // On Stop, ready jobs are intentionally not flushed: clear() promises
    // no callback after it returns. Their pending buffers survive for the
    // next registered sink.
}

fn flush_ready(ready: &mut VecDeque<u64>, queued: &mut HashSet<u64>, sink: &mut SinkFn) {
    while let Some(id) = ready.pop_front() {
        queued.remove(&id);
        flush_job(id, sink);
    }
}

fn flush_job(id: u64, sink: &mut SinkFn) {
    // Resolve by id, never position: the job may have been forgotten
    // between the message being queued and now.
    let Some(job) = crate::jobs().lock().unwrap().get(&id).cloned() else {
        return;
    };
    let (events, has_terminal) = {
        let mut pending = job.pending.lock().unwrap();
        if !pending.dirty && pending.events.is_empty() {
            return;
        }
        pending.dirty = false;
        pending.volatile_start = 0;
        (
            std::mem::take(&mut pending.events),
            std::mem::take(&mut pending.has_terminal),
        )
    };
    // Terminal state comes from the event, not the stored state: the
    // worker pushes Completed/Failed/Cancelled *before* set_state, so a
    // batch flushed in between would otherwise report Running.
    let state = if has_terminal {
        terminal_state(&events).unwrap_or_else(|| *job.state.lock().unwrap())
    } else {
        *job.state.lock().unwrap()
    };
    // Terminal delivery mirrors poll_events: take (never clone) output
    // and assets so core stops retaining the duplicate markdown copy.
    let (output, assets) = if is_terminal_state(state) {
        (
            job.output.lock().unwrap().take(),
            std::mem::take(&mut *job.assets.lock().unwrap()),
        )
    } else {
        (None, Vec::new())
    };
    // Snapshot after the terminal take: the view already mirrors this
    // state (set_state / the terminal event updated it).
    let view = job.view.lock().unwrap().clone();
    // Word count is a terminal-batch fact: it is computed once from the
    // final Markdown, never per streamed delta.
    let word_count = if is_terminal_state(state) {
        output
            .as_deref()
            .map(|markdown| u32::try_from(markdown.split_whitespace().count()).unwrap_or(u32::MAX))
            .unwrap_or(0)
    } else {
        0
    };
    let engine_label = view.engine_label.as_bytes().to_vec();
    let status_detail = view.status_detail.as_bytes().to_vec();
    // No lock is held here: the callback is free to do host work (it
    // must still not re-enter the core, see the FFI contract).
    sink(EventBatch {
        job_id: id,
        state,
        events,
        output,
        assets,
        view,
        engine_label,
        status_detail,
        word_count,
    });
}

fn terminal_state(events: &[JobEvent]) -> Option<JobState> {
    events.iter().rev().find_map(|e| match e {
        JobEvent::Completed => Some(JobState::Succeeded),
        JobEvent::Failed { .. } => Some(JobState::Failed),
        JobEvent::Cancelled => Some(JobState::Cancelled),
        _ => None,
    })
}
