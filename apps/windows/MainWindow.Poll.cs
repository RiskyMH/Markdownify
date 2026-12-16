using System.Diagnostics;
using System.Runtime.InteropServices;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using System.Runtime.CompilerServices;

namespace Markdownify;

public sealed partial class MainWindow : Window
{
    // ---------------------------------------------------------------
    // Core event sink (push delivery)
    // ---------------------------------------------------------------
    private GCHandle _coreEventHandle;
    private bool _coreEventsClosed;
    private bool _abiMismatchLogged;

    // Activity-log lines kept per job.
    private const int MaxLogLines = 200;
    // Durations at or above this get the elapsed suffix in the log.
    private const uint LogDurationSuffixMs = 1000;

    /// <summary>
    /// Registers the process-wide push sink once (constructor, UI
    /// thread). Every job's batches arrive on the core's single native
    /// dispatcher thread; <see cref="OnCoreEvent"/> hops to the UI
    /// thread and the job is resolved there by core id.
    /// </summary>
    private unsafe void RegisterCoreEvents()
    {
        if (_coreEventHandle.IsAllocated) return; // exactly one registration
        // One probe per process: a wrong struct mirror would corrupt every
        // event read in the callback, so surface it in startup.log early.
        CoreBridge.VerifyLayout();
        _coreEventHandle = GCHandle.Alloc(new CoreEventRouter(DispatcherQueue, this));
        try
        {
            if (!CoreBridge.SetEventCallback(
                    (delegate* unmanaged[Cdecl]<IntPtr, CoreBridge.MdBatch*, void>)&OnCoreEvent,
                    GCHandle.ToIntPtr(_coreEventHandle)))
            {
                App.StartupLog("Core event callback registration failed");
            }
        }
        catch (Exception ex)
        {
            // Keep the window usable: a missing/broken core already turns
            // each conversion start into a visible per-job error.
            App.StartupLog($"Core event callback registration failed: {ex}");
        }
    }

    /// <summary>
    /// Native sink callback. Runs on the core dispatcher thread (a
    /// native thread with no WinRT apartment and no managed sync
    /// context), one call at a time: it may only read the borrowed
    /// typed batch, copy it to managed values, touch the router, and
    /// post to the UI queue. No md_* call, no XAML, no blocking, and
    /// never let an exception unwind across the C ABI.
    /// </summary>
    [UnmanagedCallersOnly(CallConvs = new[] { typeof(CallConvCdecl) })]
    private static unsafe void OnCoreEvent(IntPtr ctx, CoreBridge.MdBatch* batch)
    {
        try
        {
            if (ctx == IntPtr.Zero || batch == null) return;
            if (GCHandle.FromIntPtr(ctx).Target is not CoreEventRouter router) return;
            router.Post(CoreBridge.CopyBatch(batch));
        }
        catch (Exception)
        {
            // Never unwind into the native dispatcher.
        }
    }

    /// <summary>
    /// Routing target rooted by the GCHandle handed to the sink as
    /// ctx. Deliberately tiny: the callback thread never touches a Job,
    /// a XAML element, or the window itself - only this object.
    /// </summary>
    private sealed class CoreEventRouter
    {
        private readonly DispatcherQueue _queue;
        private readonly WeakReference<MainWindow> _window;

        public CoreEventRouter(DispatcherQueue queue, MainWindow window)
        {
            _queue = queue;
            _window = new WeakReference<MainWindow>(window);
        }

        public void Post(CoreBridge.CoreBatch batch)
        {
            // TryEnqueue returns false once the window's queue is
            // shutting down: the batch is dropped, which is fine
            // because Closed cleared the sink and forgot the jobs.
            _ = _queue.TryEnqueue(() =>
            {
                if (_window.TryGetTarget(out var window)) window.ApplyBatch(batch);
            });
        }
    }

    /// <summary>Short English label for an MdJobPhase (no trailing ellipsis: it is also the row subtitle).</summary>
    private static string PhaseLabel(int phase) => phase switch
    {
        CoreBridge.MdPhaseQueued => "Queued",
        CoreBridge.MdPhaseRunning => "Converting",
        CoreBridge.MdPhaseOcr => "Recognizing text",
        CoreBridge.MdPhaseSpeech => "Transcribing",
        CoreBridge.MdPhaseCaptions => "Reading captions",
        CoreBridge.MdPhaseReflow => "Reflowing",
        CoreBridge.MdPhaseDone => "Done",
        CoreBridge.MdPhaseFailed => "Failed",
        CoreBridge.MdPhaseCancelled => "Cancelled",
        _ => "Converting",
    };

    /// <summary>Short name of an MdEngineKind for the inspector's Engine row.</summary>
    private static string EngineKindLabel(int kind) => kind switch
    {
        CoreBridge.MdEngineOcr => "OCR",
        CoreBridge.MdEngineSpeech => "Speech",
        CoreBridge.MdEngineCaptions => "Captions",
        CoreBridge.MdEngineRichText => "Rich text",
        CoreBridge.MdEngineContacts => "Contacts",
        CoreBridge.MdEngineText => "Text",
        CoreBridge.MdEnginePdfText => "PDF text",
        CoreBridge.MdEnginePdfRender => "PDF render",
        CoreBridge.MdEngineOther => "Other",
        _ => "",
    };

    /// <summary>
    /// Inspector Engine text ("&lt;Kind&gt; · &lt;label&gt;"), or null when the
    /// core supplied no label: the row is hidden rather than showing a
    /// placeholder. The core's label already names the concrete engine.
    /// </summary>
    private static string? EngineDisplay(int kind, string? label)
    {
        if (string.IsNullOrWhiteSpace(label)) return null;
        // Windows registers no host engine (OCR is Windows.Media.Ocr,
        // speech is SAPI), so the core's generic "host engine" label is
        // shown verbatim if it ever appears - never relabeled as another
        // platform's engine.
        var kindLabel = EngineKindLabel(kind);
        return kindLabel.Length == 0 ? label : $"{kindLabel} · {label}";
    }

    /// <summary>A streaming speech/captions job (phase first, media flags as fallback).</summary>
    private static bool IsStreamingJob(Job job) =>
        job.Phase is CoreBridge.MdPhaseSpeech or CoreBridge.MdPhaseCaptions
        || (job.IsRunning && !job.IsPaused && (job.IsAudio || job.IsVideo));

    private static string StreamingLabel(Job job) =>
        job.Phase == CoreBridge.MdPhaseCaptions
            || (job.Phase != CoreBridge.MdPhaseSpeech && job.IsVideo)
            ? "Reading captions"
            : "Transcribing";

    private static void AppendLog(Job job, string message, uint durationMs)
    {
        if (string.IsNullOrWhiteSpace(message)) return;
        while (job.Log.Count >= MaxLogLines) job.Log.RemoveAt(0);
        job.Log.Add(durationMs >= LogDurationSuffixMs
            ? $"{message} · {FormatElapsed(durationMs)}"
            : message);
    }

    private static void AppendFinished(Job job)
    {
        while (job.Log.Count >= MaxLogLines) job.Log.RemoveAt(0);
        job.Log.Add($"Finished in {FormatElapsed(ElapsedMs(job))}");
    }

    /// <summary>Milliseconds since the job's clock started (clamped to u32).</summary>
    private static uint ElapsedMs(Job job)
    {
        var clock = job.Clock ??= System.Diagnostics.Stopwatch.StartNew();
        return clock.ElapsedMilliseconds > uint.MaxValue
            ? uint.MaxValue
            : (uint)clock.ElapsedMilliseconds;
    }

    /// <summary>
    /// Activity-log elapsed suffix: "0.4 s" under ten seconds (one decimal),
    /// "12 s" up to a minute, then "1 m 05 s". Truncates so the threshold and
    /// the printed value always agree.
    /// </summary>
    private static string FormatElapsed(uint milliseconds)
    {
        if (milliseconds < 10_000)
        {
            var tenths = milliseconds / 100;
            return $"{tenths / 10}.{tenths % 10} s";
        }
        var seconds = milliseconds / 1000;
        if (seconds < 60) return $"{seconds} s";
        return $"{seconds / 60} m {seconds % 60:00} s";
    }

    /// <summary>
    /// UI-thread entry point for one coalesced batch. The sink is
    /// global, so the job is resolved by core id: several jobs
    /// interleave, and a batch may outlive its job (removed/restarted).
    /// </summary>
    private bool ApplyBatch(CoreBridge.CoreBatch batch)
    {
        if (_coreEventsClosed) return true;
        // Version skew is non-fatal (struct_size guards every field read),
        // but it must be visible once instead of silently misread.
        if (batch.AbiVersion != CoreBridge.AbiVersion && !_abiMismatchLogged)
        {
            _abiMismatchLogged = true;
            App.StartupLog(
                $"Core batch ABI version mismatch: core {batch.AbiVersion}, app {CoreBridge.AbiVersion}");
        }
        if (!_jobsByCoreId.TryGetValue(batch.JobId, out var job)) return false;
        return ApplyBatch(job, batch);
    }

    /// Runs on the UI thread. Returns true when the job is terminal.
    private bool ApplyBatch(Job job, CoreBridge.CoreBatch batch)
    {
        var deltaAny = false;
        string? failedError = null;

        foreach (var ev in batch.Events)
        {
            switch (ev.Type)
            {
                case CoreBridge.MdEventProgress:
                    if (ev.HasPercent) job.Percent = ev.Percent;
                    if (!job.IsPaused && ev.Loggable) AppendLog(job, ev.Message ?? "", ev.DurationMs);
                    break;
                case CoreBridge.MdEventOutputDelta:
                    if (job.IsPaused) break;
                    if (job.ResumeClearOnDelta)
                    {
                        job.ClearRawOutput();
                        job.ResumeClearOnDelta = false;
                    }
                    job.AppendRawOutput(ev.Text ?? "");
                    deltaAny = true;
                    break;
                case CoreBridge.MdEventFailed:
                    failedError = ev.Error ?? ev.Message;
                    break;
            }
        }

        job.Phase = batch.Phase;
        if (EngineDisplay(batch.EngineKind, batch.EngineLabel) is { } engine)
            job.EngineUsed = engine;

        var terminal = batch.IsTerminal;
        if (terminal)
        {
            job.WordCount = batch.WordCount > int.MaxValue ? int.MaxValue : (int)batch.WordCount;
            switch (batch.State)
            {
                case CoreBridge.MdStateSucceeded:
                    job.CoreAlive = false;
                    job.IsPaused = false;
                    job.IsRunning = false;
                    job.IsError = false;
                    if (batch.Output is { } finalText) job.SetRawOutput(finalText);
                    else job.MaterializeRawOutput();
                    job.Output = job.RawOutput;
                    if (job.Reflowed) ApplyReflowAsync(job);
                    job.Percent = 100;
                    job.Status = "Done";
                    AppendFinished(job);
                    break;
                case CoreBridge.MdStateFailed:
                    job.CoreAlive = false;
                    job.IsRunning = false;
                    job.IsError = true;
                    job.Status = failedError ?? "Conversion failed";
                    AppendFinished(job);
                    job.MaterializeRawOutput();
                    job.Output = job.RawOutput;
                    break;
                case CoreBridge.MdStateCancelled:
                    job.CoreAlive = job.IsPaused && job.IsCheckpointable;
                    job.IsRunning = false;
                    // A plain cancel renders nothing in the row; the phase
                    // makes that explicit even if the batch still carried a
                    // running phase.
                    job.Phase = CoreBridge.MdPhaseCancelled;
                    if (failedError is { } cancelError)
                    {
                        // Cancelled because of an error: the row keeps the
                        // reason (a plain cancel stays silent).
                        job.IsError = true;
                        job.Status = cancelError;
                    }
                    else
                    {
                        job.Status = job.IsPaused
                            ? (job.IsCheckpointable ? "Paused" : "Stopped")
                            : "Cancelled";
                    }
                    job.MaterializeRawOutput();
                    job.Output = job.RawOutput;
                    break;
            }
        }
        else if (!job.IsPaused)
        {
            job.Status = PhaseLabel(batch.Phase);
        }

        if (terminal)
        {
            // A paused job stays resumable (checkpoint or restart): keep
            // its source. Removed/closing jobs clean up in RemoveJobs.
            if (!job.IsPaused) CleanupTempSource(job);
            try { CoreBridge.Forget(batch.JobId); } catch (Exception) { }
            HandleTerminalChild(job);
            ShowStatus(job, job.IsError);
            SyncPreviewForJob(job, force: true);
        }
        else if (deltaAny)
        {
            // Output is materialized from the delta builder at the preview
            // cadence, not per batch (only the new suffix is copied); even
            // a streaming job updates at most every 250 ms.
            SyncPreviewForJob(job, force: false);
        }

        // Pill, pause button and inspector are O(selection) each; refresh
        // them at the display cadence instead of on every batch. BusyRing
        // is kept current incrementally from Job.IsRunning changes.
        if (terminal || (DateTime.UtcNow - _lastChromeSync).TotalMilliseconds >= 250)
        {
            _lastChromeSync = DateTime.UtcNow;
            RefreshPill();
            UpdatePauseButtons();
            if (IsSelected(job)) RefreshInspector();
        }
        return terminal;
    }

    private void SyncPreviewForJob(Job job, bool force)
    {
        if (!IsSelectedExpanded(job)) return;
        if (!force && (DateTime.UtcNow - job.LastPreviewSync).TotalMilliseconds < 250) return;
        job.LastPreviewSync = DateTime.UtcNow;
        if (job.IsRunning && !job.IsPaused) job.Output = job.MaterializeRawOutput();
        RefreshPreview();
    }

    private bool IsSelected(Job job) => _selection.Contains(job);

    private bool IsSelectedExpanded(Job job)
    {
        // Allocation-free form of ExpandSelection().Contains(job).
        foreach (var selected in _selection)
        {
            if (ReferenceEquals(selected, job)) return true;
            if (selected.IsFolder && job.ParentFolderId == selected.Id) return true;
        }
        return false;
    }

    private void CleanupTempSource(Job job)
    {
        if (!job.IsTempSource) return;
        try
        {
            System.IO.File.Delete(job.Path);
            // Each drop owns a GUID directory with exactly one file:
            // remove it too (Directory.Delete refuses a non-empty dir).
            if (System.IO.Path.GetDirectoryName(job.Path) is { } dir
                && System.IO.Directory.Exists(dir))
                System.IO.Directory.Delete(dir, recursive: false);
        }
        catch (Exception) { }
    }

    // ---------------------------------------------------------------
    // Pause / resume
    // ---------------------------------------------------------------
    private void PauseJob(Job job)
    {
        if (job.IsFolder)
        {
            job.IsPaused = true;
            foreach (var child in ChildrenOf(job).Where(c => c.IsRunning || c.PendingStart))
                PauseJob(child);
            UpdateFolderStatus(job);
            RefreshAfterPauseResume(job);
            return;
        }

        job.IsPaused = true;
        if (job.PendingStart)
        {
            job.Status = "Paused";
        }
        else if (job.IsCheckpointable)
        {
            job.Status = "Paused";
            if (job.CoreJobId is { } cid)
            {
                try { CoreBridge.Pause(cid); } catch (Exception) { }
            }
        }
        else
        {
            job.Status = "Stopped";
            if (job.CoreJobId is { } cid)
            {
                try { CoreBridge.Cancel(cid); } catch (Exception) { }
            }
            job.IsRunning = false;
        }
        UpdateFolderStatusFor(job);
        RefreshAfterPauseResume(job);
    }

    private void ResumeJob(Job job)
    {
        if (job.IsFolder)
        {
            job.IsPaused = false;
            foreach (var child in ChildrenOf(job).Where(c => c.IsPaused))
                ResumeJob(child);
            PumpFolder(job);
            UpdateFolderStatus(job);
            RefreshAfterPauseResume(job);
            return;
        }

        if (job.IsRunning && !job.IsPaused) { job.IsPaused = false; return; }
        if (job.Phase == CoreBridge.MdPhaseDone) { job.IsPaused = false; return; }

        // A restart after a failure must drop the stale error from the row.
        job.IsError = false;
        job.IsPaused = false;
        if (job.PendingStart)
        {
            job.PendingStart = false;
            job.IsRunning = true;
            job.Phase = CoreBridge.MdPhaseQueued;
            job.Status = "Starting…";
            StartCoreJob(job);
        }
        else if (job.IsCheckpointable && job.CoreJobId is { } cid && job.CoreAlive)
        {
            job.IsRunning = true;
            job.Phase = CoreBridge.MdPhaseRunning;
            job.Status = "Converting…";
            try { CoreBridge.Resume(cid); } catch (Exception) { }
        }
        else
        {
            job.ResumeClearOnDelta = true;
            job.IsRunning = true;
            job.Phase = CoreBridge.MdPhaseQueued;
            job.Status = "Resuming…";
            StartCoreJob(job);
        }
        UpdateFolderStatusFor(job);
        RefreshAfterPauseResume(job);
    }

    private void RefreshAfterPauseResume(Job job)
    {
        UpdateBusyRing();
        RefreshPill();
        UpdatePauseButtons();
        if (IsSelected(job) && _selected != null) ShowStatus(_selected);
        RefreshInspector();
    }

    private void PauseResume_Click(object sender, RoutedEventArgs e)
    {
        var targets = _selection.Count > 0 ? _selection.ToList() : (_selected != null ? new List<Job> { _selected } : new List<Job>());
        if (targets.Count == 0) return;
        var anyActive = targets.Any(t => (t.IsRunning || t.PendingStart) && !t.IsPaused)
            || targets.Where(t => t.IsFolder).SelectMany(ChildrenOf).Any(c => (c.IsRunning || c.PendingStart) && !c.IsPaused);
        if (anyActive)
        {
            foreach (var t in targets) PauseJob(t);
        }
        else
        {
            foreach (var t in targets) ResumeJob(t);
        }
        ApplySelection();
    }

    private void UpdatePauseButtons()
    {
        var jobs = ExpandSelection();
        var anyPaused = jobs.Any(j => j.IsPaused);
        var anyActive = jobs.Any(j => (j.IsRunning || j.PendingStart) && !j.IsPaused);
        var text = anyActive ? "Pause" : anyPaused ? "Resume" : "Pause";
        var enabled = anyActive || anyPaused;
        // Pause/resume lives only in the floating progress pill: the
        // titlebar keeps content actions only.
        PillPauseButton.Content = text;
        PillPauseButton.IsEnabled = enabled;
        // Nothing running or paused: don't offer a dead button.
        PillPauseButton.Visibility = enabled ? Visibility.Visible : Visibility.Collapsed;
    }

    /// <summary>
    /// Window closing: stop the sink first (clear blocks until no
    /// callback is in flight, so the router handle cannot be used
    /// afterwards), then tell the core to drop the jobs (cancel wakes
    /// paused workers, forget removes them from the job map), then
    /// release the handle exactly once. Never called from the callback
    /// thread: Closed runs on the UI thread.
    /// </summary>
    private void ShutdownJobs()
    {
        if (_coreEventsClosed) return;
        _coreEventsClosed = true;
        try { CoreBridge.ClearEventCallback(); } catch (Exception) { }
        foreach (var job in _jobs)
        {
            if (job.CoreJobId is { } cid)
            {
                try { CoreBridge.Cancel(cid); } catch (Exception) { }
                try { CoreBridge.Forget(cid); } catch (Exception) { }
            }
            CleanupTempSource(job);
        }
        if (_coreEventHandle.IsAllocated) _coreEventHandle.Free();
    }
}
