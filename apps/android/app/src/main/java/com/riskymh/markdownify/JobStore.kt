package com.riskymh.markdownify

import android.app.Application
import android.content.Context
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import androidx.compose.runtime.Stable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import com.sun.jna.Pointer
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job as CoroutineJob
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.coroutines.coroutineContext
import java.io.File
import java.util.UUID

/**
 * Activity-log elapsed suffix: "0.4 s" under ten seconds (one decimal),
 * "12 s" up to a minute, then "1 m 05 s". Truncates so the threshold and
 * the printed value always agree.
 */
private fun formatElapsed(milliseconds: Long): String {
    val ms = milliseconds.coerceIn(0L, 0xFFFF_FFFFL)
    if (ms < 10_000L) {
        val tenths = ms / 100
        return "${tenths / 10}.${tenths % 10} s"
    }
    val seconds = ms / 1000
    if (seconds < 60) return "$seconds s"
    return "${seconds / 60} m ${(seconds % 60).toString().padStart(2, '0')} s"
}

/**
 * Session store. Held by [JobStoreViewModel], not `remember`: a
 * configuration change must not drop the session list nor leave the
 * store's SupervisorJob running invisibly. All mutations happen on the
 * main thread; the core's event sink is a push callback on a native
 * dispatcher thread, so it only posts batches to Main and never touches
 * job state itself.
 */
@Stable
class JobStore(context: Context) {
    private val appContext: Context = context.applicationContext
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)

    private val mainHandler = Handler(Looper.getMainLooper())

    /**
     * The one push sink. JNA holds callbacks weakly, so this strong field
     * is what keeps the callback object alive for the store's lifetime
     * (a collected callback would crash the dispatcher thread). Registered
     * in [init], removed in [close].
     */
    private val eventCallback = object : EventCallback {
        override fun invoke(ctx: Pointer?, batch: Pointer?) {
            // Core dispatcher thread: no md_* calls, no blocking, and no
            // Compose state here. readBatch copies every borrowed MdStr
            // (the pointers die when this call returns) into a plain
            // Kotlin object; applyBatch consumes it on Main.
            if (batch == null) return
            val parsed = try {
                CoreBridge.readBatch(batch)
            } catch (t: Throwable) {
                Log.e("JobStore", "Dropping unreadable event batch", t)
                return
            }
            mainHandler.post { applyBatch(parsed) }
        }
    }

    /** Set on the main thread by [close]; posted batches become no-ops. */
    @Volatile
    private var closed = false

    private val reflowJobs = mutableMapOf<UUID, CoroutineJob>()

    /** Per-job preview throttle. Main thread only. */
    private val lastSyncMs = mutableMapOf<UUID, Long>()

    /**
     * parent id -> children, kept in step with [jobs] by [addJob] and
     * [removeJobsWhere] (main thread only), so per-folder lookups never
     * scan the whole SnapshotStateList.
     */
    private val childrenIndex = mutableMapOf<UUID, MutableList<Job>>()

    /** core job id -> job, kept in step with coreJobId publication/removal. */
    private val jobsByCoreId = mutableMapOf<Long, Job>()

    /** One debounced prune in flight (terminal batches arrive in bursts). */
    private var pruneScheduled = false

    /**
     * Batches that arrived before startCore could publish the core id on
     * Main (the sink may deliver as soon as the core queues the job).
     * Keyed by core id, replayed in order when the id is assigned.
     * Main thread only.
     */
    private val pendingBatches = mutableMapOf<Long, MutableList<CoreBatch>>()

    /** Core ids that already have a buffer-expiry runnable posted. */
    private val bufferTimeouts = mutableSetOf<Long>()

    /**
     * Pending VIEW/SEND payload. It lives here, not in the activity: on
     * rotation the activity is recreated (and re-delivers its launch
     * intent), so activity-held state either loses a payload mid-copy or
     * imports it twice. Consumed only once the copy is done.
     */
    var incomingUris: List<Uri> by mutableStateOf(emptyList())
        private set
    var incomingTexts: List<String> by mutableStateOf(emptyList())
        private set
    private var importingIncoming = false

    /** Hand a VIEW/SEND payload from the activity intent to the store. */
    fun deliverIncoming(uris: List<Uri>, texts: List<String>) {
        if (uris.isEmpty() && texts.isEmpty()) return
        incomingUris = uris
        incomingTexts = texts
    }

    /** One-shot request for the UI to open detail after an intent import. */
    var openDetailRequest: Int by mutableIntStateOf(0)
        private set

    fun consumeOpenDetailRequest() { openDetailRequest = 0 }

    val jobs = mutableStateListOf<Job>()
    var selectedIds: Set<UUID> by mutableStateOf(emptySet())
        private set
    var selectedId: UUID? by mutableStateOf(null)
        private set
    var expandedFolderIds: Set<UUID> by mutableStateOf(emptySet())
        private set
    var searchText: String by mutableStateOf("")
    var showingInspector: Boolean by mutableStateOf(false)
    /** Multi-select mode (long-press): checkboxes + selection app bar. */
    var selectionMode: Boolean by mutableStateOf(false)
        private set

    private val cacheRoot: File get() = File(appContext.cacheDir, IMPORT_CACHE_DIR)

    init {
        // One-time materialization of default values, then push the
        // stored values into the core. A failure here (core not loaded)
        // must not be silent: conversions would run with defaults.
        SettingsApplier.materializeDefaults(appContext)
        runCatching { SettingsApplier.applyAll(appContext) }
            .onFailure { Log.e("JobStore", "Could not apply saved settings at startup", it) }
        // One global push sink: every conversion's events arrive through
        // eventCallback (strongly held above).
        activeStore = this
        CoreBridge.checkLayout()
        if (!CoreBridge.setEventCallback(eventCallback)) {
            Log.e("JobStore", "Could not register the core event callback")
        }
        // Cache copies of imported files (md-in/<uuid>/) outlive their
        // jobs only across process death (jobs are in-memory). Sweep stale
        // batch dirs on start; recent ones are kept because an incoming
        // intent import may already be copying into one while this IO
        // sweep runs.
        scope.launch(Dispatchers.IO) {
            val cutoff = System.currentTimeMillis() - CACHE_GC_AGE_MS
            cacheRoot.listFiles()?.forEach { dir ->
                if (dir.lastModified() < cutoff) runCatching { dir.deleteRecursively() }
            }
        }
    }

    /**
     * Terminal cleanup (ViewModel.onCleared). Remove the push sink first
     * (main thread, before the scope dies): md_clear_event_callback blocks
     * until the dispatcher stopped and no callback is in flight, and the
     * callback only posts to the main handler, so this cannot deadlock.
     * Never call it from the callback itself. Then cancel/forget the core
     * jobs (their terminal batches will not be delivered).
     */
    fun close() {
        closed = true
        // One sink is global: only the store that registered it may clear
        // it (a new store can register before the previous one is cleared).
        if (activeStore === this) {
            CoreBridge.clearEventCallback()
            activeStore = null
        }
        for (job in jobs) job.coreJobId?.let { coreId ->
            CoreBridge.cancel(coreId)
            CoreBridge.forget(coreId)
        }
        pendingBatches.clear()
        bufferTimeouts.clear()
        lastSyncMs.clear()
        childrenIndex.clear()
        jobsByCoreId.clear()
        scope.cancel()
    }

    /** Add to the observable list and both lookup indexes together. */
    private fun addJob(job: Job) {
        jobs.add(job)
        job.parentId?.let { childrenIndex.getOrPut(it) { mutableListOf() }.add(job) }
        job.coreJobId?.let { jobsByCoreId[it] = job }
    }

    /** Remove from the indexes; callers remove from [jobs] themselves. */
    private fun unindexJob(job: Job) {
        job.parentId?.let { parent ->
            childrenIndex[parent]?.let { kids ->
                kids.remove(job)
                if (kids.isEmpty()) childrenIndex.remove(parent)
            }
        }
        job.coreJobId?.let { coreId -> if (jobsByCoreId[coreId] === job) jobsByCoreId.remove(coreId) }
    }

    private fun removeJobsWhere(predicate: (Job) -> Boolean) {
        val removed = jobs.filter(predicate)
        if (removed.isEmpty()) return
        for (job in removed) unindexJob(job)
        jobs.removeAll(predicate)
    }

    val selected: Job? get() = jobs.firstOrNull { it.id == selectedId }

    /**
     * Read-only view of the maintained index. Callers must also read
     * [jobs] (or a derived state of it) so they recompose when it changes;
     * the index itself is plain main-thread data.
     */
    val childrenByParent: Map<UUID, List<Job>> get() = childrenIndex

    fun childrenOf(parent: Job): List<Job> = childrenIndex[parent.id] ?: emptyList()

    val topLevelJobs: List<Job> get() = jobs.filter { it.parentId == null }

    fun visibleTopLevelJobs(): List<Job> {
        if (searchText.isEmpty()) return topLevelJobs
        val byParent = childrenByParent
        val q = searchText
        return topLevelJobs.filter { job ->
            job.name.contains(q, ignoreCase = true) ||
                (byParent[job.id] ?: emptyList()).any { it.name.contains(q, ignoreCase = true) }
        }
    }

    fun childVisible(child: Job, parent: Job): Boolean =
        expandedFolderIds.contains(parent.id) ||
            (searchText.isNotEmpty() && child.name.contains(searchText, ignoreCase = true))

    // Derived once per snapshot change instead of once per reader: the app
    // bar, detail pane, inspector and progress pill all read these in the
    // same composition.
    private val selectedJobsState = derivedStateOf {
        val byParent = childrenByParent
        val picked = jobs.filter { selectedIds.contains(it.id) }
        // A folder stands for its children: copy/save/share act on files,
        // never on the folder row (its own output is empty). Expand every
        // picked folder, dedupe, and keep list order.
        val expanded = mutableListOf<Job>()
        val seen = mutableSetOf<UUID>()
        for (job in picked) {
            val targets = if (job.isFolder) byParent[job.id] ?: emptyList() else listOf(job)
            for (target in targets) if (seen.add(target.id)) expanded.add(target)
        }
        // Fall back to the focused job only when it is not an unscanned
        // folder: there is nothing to copy or save from one.
        if (expanded.isEmpty()) selected?.takeIf { !it.isFolder }?.let { listOf(it) } ?: emptyList()
        else expanded
    }

    /** Folder parents are represented by their children once scanned. */
    val selectedJobs: List<Job> get() = selectedJobsState.value

    private val detailJobsState = derivedStateOf {
        // Read the list too: a folder's children can change without
        // selectedJobs' (structurally equal) value changing.
        val all = jobs
        val picked = selectedJobs
        val first = picked.singleOrNull()
        if (first != null && first.isFolder && all.isNotEmpty()) {
            val kids = childrenOf(first)
            if (kids.isNotEmpty()) return@derivedStateOf kids
        }
        picked
    }

    /** What the detail pane shows: folder selection expands to children. */
    val detailJobs: List<Job> get() = detailJobsState.value

    fun combinedText(picked: List<Job>): String =
        if (picked.size <= 1) picked.firstOrNull()?.output ?: ""
        else picked.joinToString("\n\n---\n\n") { "## ${it.name}\n\n${it.output}" }

    fun select(id: UUID?) {
        selectedId = id
        selectedIds = id?.let { setOf(it) } ?: emptySet()
    }

    fun setSelection(ids: Set<UUID>) {
        selectedIds = ids
        selectedId = jobs.firstOrNull { ids.contains(it.id) }?.id
    }

    /** Long-press: toggle one row in/out of the multi-selection. */
    fun toggleSelected(id: UUID) {
        selectedIds = if (selectedIds.contains(id)) selectedIds - id else selectedIds + id
        selectedId = if (selectedIds.contains(id)) id
            else jobs.firstOrNull { selectedIds.contains(it.id) }?.id ?: selectedId
    }

    /** Long-press outside selection mode: enter mode with that row picked. */
    fun enterSelectionMode(id: UUID) {
        selectionMode = true
        selectedIds = setOf(id)
        selectedId = id
    }

    /** Tap/long-press inside selection mode; empty selection exits mode. */
    fun toggleInSelection(id: UUID) {
        toggleSelected(id)
        if (selectedIds.isEmpty()) exitSelectionMode()
    }

    /** Exit selection mode: clear the multi-pick (single preview selection kept). */
    fun exitSelectionMode() {
        selectionMode = false
        selectedIds = emptySet()
    }

    fun selectAll() {
        setSelection(jobs.filter { !it.isFolder }.map { it.id }.toSet())
    }

    fun toggleExpanded(id: UUID) {
        expandedFolderIds = if (expandedFolderIds.contains(id)) expandedFolderIds - id else expandedFolderIds + id
    }

    /** Right-click/long-press targets: whole selection if the row is in it. */
    fun contextTargets(forJob: Job): List<Job> {
        if (selectedIds.contains(forJob.id) && selectedJobs.size > 1) return selectedJobs
        if (forJob.isFolder) return childrenOf(forJob).ifEmpty { listOf(forJob) }
        return listOf(forJob)
    }

    // ---- Reflow ----

    val reflowByDefault: Boolean
        get() = appContext.getSharedPreferences("settings", Context.MODE_PRIVATE)
            .getBoolean("reflowByDefault", false)

    private fun syncOutput(job: Job) {
        // Publish the buffered live text only at the preview cadence (and at
        // terminal), never per delta.
        job.publishRawDelta()
        job.output = job.rawOutput
        if (job.reflowed && !job.isRunning) scheduleHeuristicReflow(job, job.rawOutput)
    }

    private fun scheduleHeuristicReflow(job: Job, raw: String) {
        reflowJobs[job.id]?.cancel()
        reflowJobs[job.id] = scope.launch {
            try {
                val result = withContext(Dispatchers.IO) { CoreBridge.reflow(raw) }
                if (job.reflowed && job.rawOutput == raw && job.output == raw) {
                    job.output = result
                }
            } finally {
                // Drop the handle once done, unless a newer reflow for
                // the same job replaced it in the meantime.
                if (reflowJobs[job.id] === coroutineContext[CoroutineJob]) {
                    reflowJobs.remove(job.id)
                }
            }
        }
    }

    fun setReflowed(on: Boolean, job: Job) {
        job.reflowed = on
        if (on) {
            // Publish pending deltas first so reflow sees the current
            // snapshot rather than a stale one.
            job.publishRawDelta()
            job.output = job.rawOutput
            scheduleHeuristicReflow(job, job.rawOutput)
        } else {
            syncOutput(job)
        }
    }

    fun setReflowedForJobs(picked: List<Job>, on: Boolean) {
        for (job in picked) setReflowed(on, job)
    }

    // ---- Starting conversions ----

    private fun startCore(job: Job) {
        // Restart: forget the superseded run on Main NOW, before the new id
        // exists. A late terminal batch from it then cannot resolve
        // to this job and mark the restarted one cancelled/done.
        job.coreJobId?.let { previous ->
            if (jobsByCoreId[previous] === job) jobsByCoreId.remove(previous)
            pendingBatches.remove(previous)
            job.coreJobId = null
        }
        scope.launch(Dispatchers.IO) {
            val coreId = CoreBridge.startConversion(job.sourcePath)
            if (coreId == null) {
                withContext(Dispatchers.Main) {
                    if (jobs.contains(job)) {
                        job.isRunning = false
                        job.isError = true
                        job.status = "Could not start conversion"
                        job.parentId?.let { updateFolderStatusById(it) }
                        job.parentId?.let { pumpFolderById(it) }
                    }
                }
                return@launch
            }
            // Removal can race the FFI start: if the job is gone by the
            // time the id exists, no UI job will ever claim its batches,
            // so cancel and forget it here or the core job leaks forever.
            val alive = withContext(Dispatchers.Main) {
                if (jobs.contains(job)) {
                    job.coreJobId = coreId
                    job.startedAt = SystemClock.elapsedRealtime()
                    jobsByCoreId[coreId] = job
                    // The sink may already have delivered for this id
                    // before this assignment reached Main: replay those
                    // batches in order now that the job is resolvable.
                    pendingBatches.remove(coreId)?.let { queued ->
                        for (batch in queued) applyBatch(batch)
                    }
                    true
                } else {
                    false
                }
            }
            if (!alive) {
                pendingBatches.remove(coreId)
                CoreBridge.cancel(coreId)
                CoreBridge.forget(coreId)
            }
        }
    }

    /** Create a job and start it (top-level files). */
    fun startOne(file: File, parentId: UUID? = null, displayName: String? = null): Job {
        val job = Job(
            sourcePath = file.absolutePath,
            displayName = displayName,
            parentId = parentId,
            reflowed = reflowByDefault,
            status = "Starting…",
            isRunning = true,
        )
        addJob(job)
        startCore(job)
        return job
    }

    fun convertFiles(files: List<File>) {
        val newIds = files.map { startOne(it).id }
        if (newIds.isNotEmpty()) {
            setSelection(newIds.toSet())
            // New files become the subject of the UI, not just a highlight:
            // the composition opens detail on compact (no-op on wide).
            openDetailRequest++
        }
    }

    /**
     * Folder import: folder Job + children. Supported children are
     * pendingStart and are all started (the core scheduler throttles);
     * unsupported children land as "Skipped".
     */
    fun convertFolder(inputDir: File, folderName: String) {
        val folderJob = Job(
            sourcePath = inputDir.absolutePath,
            displayName = folderName,
            isFolder = true,
            status = "Converting folder…",
            isRunning = true,
        )
        addJob(folderJob)
        expandedFolderIds = expandedFolderIds + folderJob.id
        select(folderJob.id)
        // Same as convertFiles: the new import becomes the subject of the
        // UI (detail lists the children as they are scanned in).
        openDetailRequest++
        val folderId = folderJob.id
        val reflowOn = reflowByDefault
        scope.launch(Dispatchers.IO) {
            // SAF trees are already materialized into the cache by
            // Ingest.copyTree, so this walks plain files. md_scan_folder is
            // not used here on purpose: its visitor returns void (no
            // cancellation hook), while this walk can stop when the store's
            // scope is cancelled; it also keeps the File itself for
            // Job.sourcePath. Each entry is classified by the core instead.
            val files = inputDir.walkTopDown()
                // Prune hidden directories, not just hidden files.
                .onEnter { dir -> dir == inputDir || !dir.name.startsWith(".") }
                .filter { it.isFile && !it.name.startsWith(".") }
                .sortedBy { it.absolutePath }
                .toList()
            // Build the finished Jobs here, on IO: classification, stat and
            // size formatting are the expensive part and the constructor
            // would redo them on whichever thread it runs.
            val children = files.map { file ->
                coroutineContext.ensureActive()
                val fileClass = CoreBridge.classify(file.absolutePath)
                val rel = file.absolutePath.removePrefix(inputDir.absolutePath)
                    .trimStart('/').ifEmpty { file.name }
                if (fileClass?.supported == true) {
                    Job(
                        sourcePath = file.absolutePath,
                        displayName = rel,
                        parentId = folderId,
                        reflowed = reflowOn,
                        pendingStart = true,
                        status = "Queued",
                        preclassified = fileClass,
                        precomputedSize = file.length(),
                    )
                } else {
                    Job(
                        sourcePath = file.absolutePath,
                        displayName = rel,
                        parentId = folderId,
                        status = "Skipped - unsupported type",
                        isSkipped = true,
                        preclassified = fileClass,
                        precomputedSize = file.length(),
                    ).apply {
                        output = "Skipped - unsupported type."
                        replaceRawOutput(output)
                    }
                }
            }
            // Only the observable list append happens on Main.
            withContext(Dispatchers.Main) {
                if (!jobs.contains(folderJob)) return@withContext
                for (child in children) addJob(child)
                updateFolderStatusById(folderId)
                pumpFolderById(folderId)
            }
        }
    }

    private fun pumpFolderById(folderId: UUID) {
        val folder = jobs.firstOrNull { it.id == folderId } ?: return
        if (folder.isPaused) return
        for (child in childrenOf(folder)) {
            if (child.pendingStart && !child.isPaused) {
                child.pendingStart = false
                child.isRunning = true
                child.status = "Starting…"
                startCore(child)
            }
        }
        updateFolderStatusById(folderId)
    }

    // ---- Pause / resume ----

    fun pauseJob(job: Job) {
        if (job.isFolder) {
            job.isPaused = true
            for (child in childrenOf(job)) if (child.isRunning || child.pendingStart) pauseJob(child)
            updateFolderStatusById(job.id)
            return
        }
        job.isPaused = true
        job.isRunning = false
        job.status = if (job.isCheckpointable) "Paused" else "Stopped"
        job.coreJobId?.let { coreId ->
            scope.launch(Dispatchers.IO) {
                if (job.isCheckpointable) CoreBridge.pause(coreId) else CoreBridge.cancel(coreId)
            }
        }
        job.parentId?.let { updateFolderStatusById(it) }
    }

    fun resumeJob(job: Job) {
        if (job.isRunning || job.phase == CoreBatch.PHASE_DONE) {
            job.isPaused = false
            return
        }
        if (job.isFolder) {
            job.isPaused = false
            for (child in childrenOf(job)) if (child.isPaused) resumeJob(child)
            pumpFolderById(job.id)
            updateFolderStatusById(job.id)
            return
        }
        job.isPaused = false
        job.isRunning = true
        val coreId = job.coreJobId
        when {
            job.pendingStart -> {
                job.pendingStart = false
                job.status = "Starting…"
                startCore(job)
            }
            job.isCheckpointable && coreId != null -> {
                job.status = "Converting…"
                scope.launch(Dispatchers.IO) { CoreBridge.resume(coreId) }
            }
            else -> {
                job.resumeClearOnDelta = true
                job.status = "Resuming…"
                startCore(job)
            }
        }
        job.parentId?.let { updateFolderStatusById(it) }
    }

    fun togglePause(job: Job) {
        when {
            job.isRunning || job.pendingStart -> pauseJob(job)
            job.isPaused -> resumeJob(job)
        }
    }

    /**
     * Hard cancel (detail pane's Cancel button): stop the core job and
     * keep the row as Cancelled. Unlike [pauseJob] this never pauses a
     * checkpointable job.
     */
    fun cancelJob(job: Job) {
        if (job.isFolder) {
            for (child in childrenOf(job)) {
                if (child.isRunning || child.pendingStart || child.isPaused) cancelJob(child)
            }
            updateFolderStatusById(job.id)
            return
        }
        job.isPaused = false
        job.isRunning = false
        job.pendingStart = false
        job.status = "Cancelled"
        job.coreJobId?.let { coreId ->
            scope.launch(Dispatchers.IO) { CoreBridge.cancel(coreId) }
        }
        job.parentId?.let { updateFolderStatusById(it) }
    }

    private fun updateFolderStatusById(folderId: UUID) {
        val folder = jobs.firstOrNull { it.id == folderId } ?: return
        val kids = childrenOf(folder)
        // One pass over the children.
        var total = 0
        var running = 0
        var pending = 0
        var terminal = 0
        var failed = 0
        var skipped = 0
        for (kid in kids) {
            total++
            if (kid.isRunning && !kid.isPaused) running++
            if (kid.pendingStart && !kid.isPaused) pending++
            if (!kid.isRunning && !kid.pendingStart && !kid.isPaused) terminal++
            if (kid.isError) failed++
            if (kid.isSkipped) skipped++
        }
        folder.percent = if (total == 0) null else terminal.toFloat() / total * 100f
        folder.isRunning = running > 0 || pending > 0
        folder.status = when {
            folder.isPaused -> "Paused"
            running > 0 || pending > 0 -> "Converting… $terminal/$total"
            total == 0 -> "Done · 0 files"
            else -> "Done · ${total - failed - skipped} converted · $failed failed · $skipped skipped"
        }
    }

    // ---- Event sink (push from the core dispatcher, applied on Main) ----

    /**
     * Entry point for one coalesced batch, always on the main thread
     * (posted from [eventCallback]). The sink is global, so resolve the
     * job by core id: several jobs interleave on the same callback.
     */
    private fun applyBatch(batch: CoreBatch) {
        if (closed) return
        val coreId = batch.jobId
        if (coreId < 0) return
        val job = jobsByCoreId[coreId]
        if (job == null) {
            // Possibly a batch that raced the main-thread publication of
            // the core id in startCore; replayed once the id is assigned.
            bufferBatch(coreId, batch)
            return
        }
        applyBatch(job, coreId, batch)
    }

    private fun bufferBatch(coreId: Long, batch: CoreBatch) {
        val queued = pendingBatches.getOrPut(coreId) { mutableListOf() }
        queued.add(batch)
        // The id is published within milliseconds of the first batch;
        // anything older belongs to a job removed meanwhile. Keep the
        // newest entries (a terminal batch is always last).
        if (queued.size > MAX_BUFFERED_BATCHES) queued.removeAt(0)
        // Expire the buffer if no job ever claims it (removed job): the
        // race with startCore resolves long before this runs. One timer
        // per core id, not one per buffered batch.
        if (bufferTimeouts.add(coreId)) {
            mainHandler.postDelayed({
                bufferTimeouts.remove(coreId)
                if (pendingBatches[coreId] != null && jobsByCoreId[coreId] == null) {
                    pendingBatches.remove(coreId)
                }
            }, BUFFER_TIMEOUT_MS)
        }
    }

    /** Preview sync throttled to [PREVIEW_SYNC_INTERVAL_MS] per job (deltas can outpace the UI). */
    private fun shouldSync(job: Job): Boolean {
        val now = System.currentTimeMillis()
        val last = lastSyncMs[job.id] ?: 0L
        if (now - last <= PREVIEW_SYNC_INTERVAL_MS) return false
        lastSyncMs[job.id] = now
        return true
    }

    private fun applyBatch(job: Job, coreId: Long, batch: CoreBatch) {
        // A batch from a superseded run (job restarted with a new core id)
        // must not touch the current run's state.
        if (job.coreJobId != coreId) return
        val startedAt = job.startedAt ?: SystemClock.elapsedRealtime().also { job.startedAt = it }
        for (e in batch.events) {
            when (e.type) {
                CoreBatch.EVENT_PROGRESS -> {
                    if (job.isPaused) continue
                    val newPercent = if (e.hasPercent) e.percent else null
                    if (job.percent != newPercent) job.percent = newPercent
                    // The core decides what belongs in the Activity log;
                    // the host only applies its display cap.
                    if (e.loggable && e.message.isNotEmpty()) {
                        val line = if (e.durationMs >= LOG_DURATION_SUFFIX_MS) {
                            "${e.message} · ${formatElapsed(e.durationMs)}"
                        } else {
                            e.message
                        }
                        if (job.log.lastOrNull()?.substringBeforeLast(" · ") != e.message) {
                            job.log = (job.log + line).takeLast(MAX_LOG_LINES)
                        }
                    }
                }
                CoreBatch.EVENT_OUTPUT_DELTA -> {
                    if (job.isPaused) continue
                    if (job.resumeClearOnDelta) {
                        job.clearRawDelta()
                        job.resumeClearOnDelta = false
                    }
                    // O(1) append into the live buffer; the observable String
                    // snapshot is published on the preview cadence below.
                    job.appendRawDelta(e.text)
                    if (shouldSync(job)) syncOutput(job)
                }
            }
        }
        job.phase = batch.phase
        job.engineKind = batch.engineKind
        // Only a label the core actually supplied is shown; the engine kind
        // alone is not enough (the inspector hides the row otherwise).
        if (batch.engineLabel.isNotEmpty()) job.engineLabel = batch.engineLabel
        job.statusDetail = batch.statusDetail
        val phaseText = CoreBatch.phaseLabel(batch.phase)
        // No stale-id guard is needed here: applyBatch(batch) already
        // resolved this job BY core id, so job.coreJobId == coreId.
        when (batch.state) {
            CoreBatch.STATE_QUEUED -> if (!job.isPaused && phaseText.isNotEmpty()) job.status = phaseText
            CoreBatch.STATE_RUNNING -> if (!job.isPaused && phaseText.isNotEmpty()) job.status = phaseText
            CoreBatch.STATE_SUCCEEDED -> {
                job.isPaused = false
                job.isRunning = false
                // MdBatch.output is the terminal snapshot; empty until then.
                // Publish the buffer once more so rawOutput is never behind
                // the deltas applied since the last preview sync.
                val finalOutput = batch.output.takeIf { it.isNotEmpty() }
                if (finalOutput != null) job.replaceRawOutput(finalOutput) else job.publishRawDelta()
                if (job.reflowed) {
                    if (job.output != job.rawOutput) job.output = job.rawOutput
                    scheduleHeuristicReflow(job, job.rawOutput)
                } else if (job.output != job.rawOutput) {
                    syncOutput(job)
                }
                job.percent = 100f
                job.status = CoreBatch.phaseLabel(CoreBatch.PHASE_DONE)
                job.log = (
                    job.log + "Finished in " +
                        formatElapsed(SystemClock.elapsedRealtime() - startedAt)
                    ).takeLast(MAX_LOG_LINES)
            }
            CoreBatch.STATE_FAILED -> {
                job.isRunning = false
                job.isError = true
                job.status = CoreBatch.phaseLabel(CoreBatch.PHASE_FAILED)
                job.log = (
                    job.log + "Finished in " +
                        formatElapsed(SystemClock.elapsedRealtime() - startedAt)
                    ).takeLast(MAX_LOG_LINES)
                if (job.statusDetail.isEmpty()) {
                    job.statusDetail = batch.events
                        .lastOrNull { it.type == CoreBatch.EVENT_FAILED }
                        ?.error
                        .orEmpty()
                }
            }
            CoreBatch.STATE_CANCELLED -> {
                job.isRunning = false
                job.status = if (job.isPaused)
                    (if (job.isCheckpointable) "Paused" else "Stopped")
                else CoreBatch.phaseLabel(CoreBatch.PHASE_CANCELLED)
            }
        }
        if (batch.isTerminal) {
            // Failed/cancelled jobs keep their partial output: publish the
            // buffered text at terminal just like the success path did.
            if (batch.state != CoreBatch.STATE_SUCCEEDED) job.publishRawDelta()
            job.wordCount = batch.wordCount
            lastSyncMs.remove(job.id)
            pendingBatches.remove(coreId)
            // The run is over: stop resolving this id (a restarted job will
            // publish a new one).
            if (jobsByCoreId[coreId] === job) jobsByCoreId.remove(coreId)
            // The sink consumed the terminal output snapshot: release the
            // core job. This runs on Main, never on the callback thread.
            CoreBridge.forget(coreId)
            schedulePrune()
            job.parentId?.let { parentId ->
                updateFolderStatusById(parentId)
                pumpFolderById(parentId)
            }
        }
    }

    // ---- Incoming intents ----

    /**
     * Import the pending VIEW/SEND payload in the ViewModel scope: the
     * composition scope dies on rotation, so a copy owned by it is either
     * lost or duplicated when the activity re-delivers its intent. The
     * payload is consumed only after the copy, and a re-entrant call (new
     * composition during the copy) is a no-op; the loop handles a payload
     * that arrived while an earlier copy ran.
     */
    fun importIncoming() {
        if (importingIncoming) return
        if (incomingUris.isEmpty() && incomingTexts.isEmpty()) return
        importingIncoming = true
        scope.launch {
            try {
                while (true) {
                    val uris = incomingUris
                    val texts = incomingTexts
                    if (uris.isEmpty() && texts.isEmpty()) break
                    val (files, skipped) = withContext(Dispatchers.IO) {
                        val out = mutableListOf<File>()
                        var skipped = 0
                        for (uri in uris) {
                            val cached = copyUriToCache(appContext, uri)
                            if (cached == null) skipped++ else out.add(cached)
                        }
                        for (text in texts) ingestText(appContext, text)?.let { out.add(it) }
                        out to skipped
                    }
                    if (skipped > 0) uiMessage = "Some shared files could not be imported"
                    // Only consume the payload just copied: a newer
                    // intent may have replaced it meanwhile.
                    if (incomingUris == uris && incomingTexts == texts) {
                        incomingUris = emptyList()
                        incomingTexts = emptyList()
                    }
                    // convertFiles selects the imported jobs and requests the
                    // detail view on compact.
                    if (files.isNotEmpty()) convertFiles(files)
                }
            } finally {
                importingIncoming = false
            }
        }
    }

    // ---- Save / export ----

    /**
     * Pending save/export targets live here, not in the composition: the
     * picker result can arrive after a rotation, and the write must run in
     * this store's scope (which survives it) rather than a composition's.
     */
    var pendingSaveJob: Job? by mutableStateOf(null)
    var pendingExportJobs: List<Job> by mutableStateOf(emptyList())

    /** One-shot message for the UI snackbar (save/export result). */
    var uiMessage: String? by mutableStateOf(null)
        private set

    fun consumeUiMessage() { uiMessage = null }

    /** Surface a one-shot message in the UI snackbar (e.g. a partial import). */
    fun notify(message: String) { uiMessage = message }

    fun savePendingJob(uri: Uri) {
        val job = pendingSaveJob ?: return
        pendingSaveJob = null
        val text = job.output
        scope.launch(Dispatchers.IO) {
            val result = runCatching {
                // Application context: the write may outlive the activity.
                appContext.contentResolver.openOutputStream(uri)?.use {
                    it.write(text.toByteArray(Charsets.UTF_8))
                } ?: error("could not open the selected file")
            }
            withContext(Dispatchers.Main) {
                result.onSuccess { job.status = "Saved" }
                    .onFailure {
                        job.status = "Save failed"
                        job.statusDetail = it.message ?: "unknown error"
                        uiMessage = "Could not save: ${it.message ?: "unknown error"}"
                    }
            }
        }
    }

    fun exportPendingJobs(treeUri: Uri) {
        val targets = pendingExportJobs
        pendingExportJobs = emptyList()
        if (targets.isEmpty()) return
        scope.launch(Dispatchers.IO) {
            val ok = exportJobsToTree(appContext, treeUri, targets)
            withContext(Dispatchers.Main) {
                uiMessage = if (ok) {
                    if (targets.size == 1) "Exported 1 file" else "Exported ${targets.size} files"
                } else "Export failed"
            }
        }
    }

    // ---- Removal ----

    fun removeJobs(ids: Collection<UUID>) {
        for (id in ids.toList()) removeJob(id)
    }

    fun removeJob(id: UUID) {
        val targets = jobs.filter { it.id == id || it.parentId == id }
        val coreIds = targets.mapNotNull { it.coreJobId }
        val batchDirs = targets.mapNotNull { batchDirOf(it.sourcePath) }.toSet()
        for (target in targets) {
            reflowJobs.remove(target.id)?.cancel()
            lastSyncMs.remove(target.id)
            target.coreJobId?.let { pendingBatches.remove(it) }
        }
        removeJobsWhere { it.id == id || it.parentId == id }
        // Folder children share one md-in/<uuid> batch dir: delete it only
        // when nothing is left under it, and off the main thread after the
        // core stops writing there.
        val stillReferenced = jobs.mapNotNullTo(mutableSetOf()) { batchDirOf(it.sourcePath) }
        val unreferenced = batchDirs - stillReferenced
        if (coreIds.isNotEmpty() || unreferenced.isNotEmpty()) {
            scope.launch(Dispatchers.IO) {
                for (coreId in coreIds) {
                    CoreBridge.cancel(coreId)
                    CoreBridge.forget(coreId)
                }
                for (dir in unreferenced) runCatching { dir.deleteRecursively() }
            }
        }
        selectedIds = selectedIds - id - targets.map { it.id }.toSet()
        expandedFolderIds = expandedFolderIds - id
        if (selectedId == id || !jobs.any { it.id == selectedId }) {
            val next = jobs.firstOrNull { selectedIds.contains(it.id) }?.id
                ?: jobs.firstOrNull()?.id
            selectedId = next
            if (next != null && selectedIds.isEmpty()) selectedIds = setOf(next)
        }
        if (selectionMode && selectedIds.isEmpty()) selectionMode = false
    }

    /**
     * The md-in/<uuid> batch dir a job's source lives in: files live in
     * md-in/<uuid>/<name>, folder imports are md-in/<uuid>/ itself.
     * Null for paths outside the cache (nothing we own). The copy is kept
     * until removal so previews and open-externally keep working after
     * conversion; the init sweep reclaims leftovers.
     */
    private fun batchDirOf(sourcePath: String): File? {
        val file = File(sourcePath)
        val batchDir = if (file.isDirectory) file else file.parentFile ?: return null
        return batchDir.takeIf { it.parentFile == cacheRoot }
    }

    /**
     * Debounce the prune: terminal batches arrive in bursts (a folder
     * finishing starts the next batch of jobs), so scanning every job per
     * terminal would be O(n) each time.
     */
    private fun schedulePrune() {
        if (pruneScheduled || jobs.size <= MAX_FINISHED_JOBS) return
        pruneScheduled = true
        mainHandler.postDelayed({
            pruneScheduled = false
            if (!closed) pruneFinishedJobs()
        }, PRUNE_DEBOUNCE_MS)
    }

    /**
     * Bound the session list: finished top-level jobs otherwise keep
     * their output/raw output strings for the process lifetime. Oldest
     * finished jobs beyond the cap are dropped unless selected; running,
     * paused and folder jobs are never pruned.
     */
    private fun pruneFinishedJobs() {
        val finished = jobs.filter {
            it.parentId == null && !it.isFolder && !it.isRunning && !it.pendingStart && !it.isPaused
        }
        val excess = finished.size - MAX_FINISHED_JOBS
        if (excess <= 0) return
        val victims = finished.asSequence()
            .filter { it.id != selectedId && !selectedIds.contains(it.id) }
            .take(excess)
            .map { it.id }
            .toSet()
        if (victims.isEmpty()) return
        val batchDirs = jobs.filter { it.id in victims }.mapNotNull { batchDirOf(it.sourcePath) }.toSet()
        for (id in victims) {
            reflowJobs.remove(id)?.cancel()
            lastSyncMs.remove(id)
        }
        removeJobsWhere { it.id in victims }
        // Pruned jobs take their cached import with them instead of
        // leaving it for the next process's init sweep.
        val stillReferenced = jobs.mapNotNullTo(mutableSetOf()) { batchDirOf(it.sourcePath) }
        val unreferenced = batchDirs - stillReferenced
        if (unreferenced.isNotEmpty()) {
            scope.launch(Dispatchers.IO) {
                for (dir in unreferenced) runCatching { dir.deleteRecursively() }
            }
        }
    }

    companion object {
        /** Cache batch dirs older than this are leftovers from a dead process. */
        private const val CACHE_GC_AGE_MS = 60L * 60 * 1000
        /** Finished top-level jobs kept in the session list. */
        private const val MAX_FINISHED_JOBS = 100
        /** Unclaimed batches kept per core id while startCore publishes it. */
        private const val MAX_BUFFERED_BATCHES = 8
        /** How long an unclaimed core id may keep its buffered batches. */
        private const val BUFFER_TIMEOUT_MS = 5_000L
        /** Coalesce the finished-job prune across a burst of terminals. */
        private const val PRUNE_DEBOUNCE_MS = 1_000L
        /** Preview/output publish cadence per job, in milliseconds. */
        private const val PREVIEW_SYNC_INTERVAL_MS = 250L
        /** Activity-log lines kept per job. */
        private const val MAX_LOG_LINES = 200
        /** Durations at or above this get the elapsed suffix in the log. */
        private const val LOG_DURATION_SUFFIX_MS = 1000L
        /**
         * Store whose callback is registered in the core (one global sink);
         * main thread only. Guards a closing store from clearing a
         * newer store's registration.
         */
        private var activeStore: JobStore? = null
    }
}

/**
 * ViewModel holder for the session store. A ViewModel survives
 * configuration changes and onCleared() closes the store exactly once,
 * when the activity is really gone; a composition-scoped store would drop
 * the session list on rotation and leave its SupervisorJob (and native
 * event sink) running invisibly. Jobs are in-memory only (nothing is
 * persisted across process death), so surviving recreation is the whole
 * requirement.
 */
class JobStoreViewModel(application: Application) : AndroidViewModel(application) {
    val store = JobStore(application)

    override fun onCleared() {
        store.close()
        super.onCleared()
    }
}
