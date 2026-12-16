using System.Diagnostics;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Documents;
using Microsoft.UI.Xaml.Input;
using Windows.Storage;
using Windows.Storage.Pickers;
using Windows.System;
using Windows.UI.Core;
using System.Runtime.CompilerServices;

namespace Markdownify;

public sealed partial class MainWindow : Window
{
    // ---------------------------------------------------------------
    // Pickers / job creation
    // ---------------------------------------------------------------
    private async void OpenButton_Click(object sender, RoutedEventArgs e)
    {
        var shift = InputKeyboardSource.GetKeyStateForCurrentThread(VirtualKey.Shift);
        if (shift.HasFlag(CoreVirtualKeyStates.Down))
            await PickFolderAndImportAsync();
        else
            await PickFilesAsync();
    }

    /// <summary>Right-click menu "Open files…" (same as the default click).</summary>
    private async void OpenFilesMenu_Click(object sender, RoutedEventArgs e) => await PickFilesAsync();

    private async void OpenFolder_Click(object sender, RoutedEventArgs e) => await PickFolderAndImportAsync();

    /// <summary>
    /// Picker entry points. Both pickers can throw COMException for
    /// environmental reasons (window not foreground, no interactive
    /// desktop, shell/session issues). In an async void handler that
    /// exception would silently terminate the app, which is exactly
    /// the "click Open and it just closes" failure mode, so every
    /// picker path is caught, logged to startup.log, and surfaced in
    /// the error InfoBar instead.
    /// </summary>
    private async Task PickFilesAsync()
    {
        try
        {
            // The shell picker needs our window in the foreground;
            // showing it from a background/occluded window fails.
            Activate();
            var picker = new FileOpenPicker();
            picker.FileTypeFilter.Add("*");
            InitPicker(picker);
            var files = await picker.PickMultipleFilesAsync();
            // One list refresh for the whole pick instead of one per
            // file (VisibleJobs is O(n) per call).
            Job? last = null;
            foreach (var file in files)
                last = StartFileJob(file.Path, deferUi: true);
            if (last != null)
            {
                PruneFinishedGroups();
                RefreshVisibleJobs();
                Select(last);
                ScrollToEnd();
            }
        }
        catch (Exception ex)
        {
            ReportActionError("Open files failed", ex);
        }
    }

    private async Task PickFolderAndImportAsync()
    {
        try
        {
            Activate();
            var folder = await PickFolderAsync();
            if (folder == null) return;
            await ImportFolderAsync(folder.Path, folder.Name);
        }
        catch (Exception ex)
        {
            ReportActionError("Open folder failed", ex);
        }
    }

    private void ReportActionError(string title, Exception ex)
    {
        App.StartupLog($"{title}: {ex}");
        StatusBar.Title = title;
        StatusBar.Message = ex.Message;
        StatusBar.Severity = InfoBarSeverity.Error;
        StatusBar.IsOpen = true;
    }

    private void OpenAccelerator_Invoked(KeyboardAccelerator sender, KeyboardAcceleratorInvokedEventArgs args)
    {
        args.Handled = true;
        OpenButton_Click(this, new RoutedEventArgs());
    }

    private async Task<StorageFolder?> PickFolderAsync()
    {
        var picker = new FolderPicker();
        picker.FileTypeFilter.Add("*");
        picker.SuggestedStartLocation = PickerLocationId.DocumentsLibrary;
        InitPicker(picker);
        return await picker.PickSingleFolderAsync();
    }

    private Job StartFileJob(string path, bool isTemp = false, bool deferUi = false)
    {
        if (!deferUi) PruneFinishedGroups();
        var job = new Job(path)
        {
            Status = "Starting…",
            IsRunning = true,
            Reflowed = ReflowByDefault,
            IsTempSource = isTemp,
        };
        _jobs.Add(job);
        if (!deferUi)
        {
            RefreshVisibleJobs();
            Select(job);
            ScrollToEnd();
        }
        StartCoreJob(job);
        return job;
    }

    private void StartCoreJob(Job job)
    {
        // A restart replaces the core id. Drop the previous core job
        // first: the event sink is global, so its terminal batch would
        // not resolve to this Job and its state would leak in the
        // core. Cancel wakes a paused worker; forget drops it.
        if (job.CoreJobId is { } previous)
        {
            try { CoreBridge.Cancel(previous); } catch (Exception) { }
            try { CoreBridge.Forget(previous); } catch (Exception) { }
            SetCoreJobId(job, null);
        }
        // A (re)start is a new core job: drop the previous run's engine
        // name; the next batch fills it again when the core names one.
        job.EngineUsed = null;
        ulong? cid = null;
        try { cid = CoreBridge.StartConversion(job.Path); }
        catch (Exception) { cid = null; }
        SetCoreJobId(job, cid);
        if (cid == null)
        {
            job.IsRunning = false;
            job.IsError = true;
            job.Status = "Could not start the conversion";
            CleanupTempSource(job);
            UpdateFolderStatusFor(job);
            RefreshPill();
            return;
        }
        job.CoreAlive = true;
        job.Clock = System.Diagnostics.Stopwatch.StartNew();
        // The single registered sink delivers this job's batches; there
        // is nothing per-job to start here.
    }

    /// <summary>
    /// Sets <see cref="Job.CoreJobId"/> and keeps the batch lookup index in
    /// sync (a restart replaces the id; removal drops it).
    /// </summary>
    private void SetCoreJobId(Job job, ulong? id)
    {
        if (job.CoreJobId is { } old
            && _jobsByCoreId.TryGetValue(old, out var current)
            && ReferenceEquals(current, job))
            _jobsByCoreId.Remove(old);
        job.CoreJobId = id;
        if (id is { } now) _jobsByCoreId[now] = job;
    }

    private async Task<Job?> ImportFolderAsync(string rootPath, string folderName)
    {
        PruneFinishedGroups();
        var folderJob = new Job(rootPath)
        {
            Name = folderName,
            IsFolder = true,
            Status = "Scanning files…",
            IsRunning = true,
            Reflowed = ReflowByDefault,
        };
        _jobs.Add(folderJob);
        RefreshVisibleJobs();
        Select(folderJob);

        var found = await Task.Run(() =>
        {
            var list = new List<(string Full, string Rel, CoreBridge.FileClass? Class, long Size)>();
            try
            {
                // The core walk is the same one folder conversion uses
                // (iterative, symlink-cycle safe, hidden entries skipped).
                // There is no cancellation token on either side: the
                // visitor is synchronous, so the scan cannot be cancelled
                // mid-way.
                CoreBridge.ScanFolder(rootPath, (rel, fileClass) =>
                {
                    var full = System.IO.Path.Combine(
                        rootPath, rel.Replace('/', System.IO.Path.DirectorySeparatorChar));
                    long size = 0;
                    try { size = new System.IO.FileInfo(full).Length; }
                    catch (Exception) { /* vanished/unreadable: 0 */ }
                    list.Add((full, rel, fileClass, size));
                });
            }
            catch (Exception) { /* core unavailable / unreadable folder: result stays empty */ }
            // The core walk is directory order; sort by name for a
            // stable list order.
            list.Sort((a, b) => string.Compare(a.Rel, b.Rel, StringComparison.OrdinalIgnoreCase));
            return list;
        });

        // The folder row can be removed while the scan runs; don't
        // re-add its children after that.
        if (!_jobs.Contains(folderJob)) return null;

        foreach (var (full, rel, fileClass, size) in found)
        {
            // The classification comes from the background scan: no core
            // call and no file I/O while building rows on the UI thread.
            if (fileClass is { Supported: true })
            {
                _jobs.Add(new Job(full, fileClass, size)
                {
                    RelName = rel,
                    ParentFolderId = folderJob.Id,
                    Status = "Queued",
                    PendingStart = true,
                    Reflowed = ReflowByDefault,
                });
            }
            else
            {
                var note = $"Unsupported file type: {rel}";
                var skipped = new Job(full, fileClass, size)
                {
                    RelName = rel,
                    ParentFolderId = folderJob.Id,
                    Status = "Skipped - unsupported type",
                    IsSkipped = true,
                    Output = note,
                };
                skipped.SetRawOutput(note);
                _jobs.Add(skipped);
            }
        }
        RefreshVisibleJobs();
        ScrollToEnd();
        PumpFolder(folderJob);
        UpdateFolderStatus(folderJob);
        RefreshPill();
        return folderJob;
    }

    private List<Job> ChildrenOf(Job folder) =>
        _childrenByFolder.TryGetValue(folder.Id, out var kids) ? kids : EmptyChildren;

    private static readonly List<Job> EmptyChildren = new();

    private Job? FolderOf(Job job) =>
        job.ParentFolderId is { } id
        && _jobsById.TryGetValue(id, out var folder)
        && folder.IsFolder
            ? folder
            : null;

    /// <summary>
    /// Starts queued children in bounded batches: a folder with hundreds of
    /// files would otherwise open every core job at once. Terminal batches
    /// call this again to refill the free slots.
    /// </summary>
    private const int MaxConcurrentFolderJobs = 8;

    private void PumpFolder(Job folder)
    {
        if (folder.IsPaused) return;
        var kids = ChildrenOf(folder);
        var active = kids.Count(c => c.IsRunning && !c.IsPaused);
        foreach (var child in kids)
        {
            if (active >= MaxConcurrentFolderJobs) break;
            if (!child.PendingStart || child.IsPaused) continue;
            child.PendingStart = false;
            child.IsRunning = true;
            child.Status = "Starting…";
            StartCoreJob(child);
            if (child.IsRunning && !child.IsPaused) active++;
        }
    }

    /// <summary>One child reached a terminal state: refill and refresh.</summary>
    private void HandleTerminalChild(Job job)
    {
        if (FolderOf(job) is not { } folder) return;
        PumpFolder(folder);
        UpdateFolderStatus(folder);
    }

    private void UpdateFolderStatus(Job folder)
    {
        if (!folder.IsFolder) return;
        if (!_folderStats.TryGetValue(folder.Id, out var stats))
        {
            stats = new FolderStats();
            foreach (var kid in ChildrenOf(folder)) stats.Add(ChildFlags.Of(kid));
            _folderStats[folder.Id] = stats;
        }
        var total = stats.Total;
        folder.ChildCount = total;
        folder.Percent = total == 0 ? null : (float)stats.Terminal / total * 100f;
        folder.IsRunning = stats.Active > 0;
        // No terminal summary: the trailing badge carries "N files" when
        // idle (see Job.TrailingText) and the subtitle is live text only
        // while the folder is working (pause stays visible while winding
        // down). Done folders keep one clean line.
        folder.Status = folder.IsPaused
            ? "Paused"
            : folder.IsRunning
                ? $"Converting {stats.Terminal}/{total}"
                : "";
    }

    private void UpdateFolderStatusFor(Job job)
    {
        if (FolderOf(job) is { } folder) UpdateFolderStatus(folder);
    }

    /// <summary>Per-child facts the folder counters are maintained from.</summary>
    private readonly record struct ChildFlags(bool Running, bool Pending, bool Paused)
    {
        public static ChildFlags Of(Job job) =>
            new(job.IsRunning, job.PendingStart, job.IsPaused);

        public bool IsActive => (Running || Pending) && !Paused;
        public bool IsTerminal => !Running && !Pending && !Paused;
    }

    /// <summary>
    /// Incremental counts for one folder: updated on every child property
    /// change instead of rescanning the folder per terminal batch.
    /// </summary>
    private sealed class FolderStats
    {
        public int Total;
        public int Active;
        public int Terminal;

        public void Add(ChildFlags f)
        {
            Total++;
            if (f.IsActive) Active++;
            if (f.IsTerminal) Terminal++;
        }

        public void Remove(ChildFlags f)
        {
            Total--;
            if (f.IsActive) Active--;
            if (f.IsTerminal) Terminal--;
        }

        public void Update(ChildFlags old, ChildFlags now)
        {
            if (old.IsActive != now.IsActive) Active += now.IsActive ? 1 : -1;
            if (old.IsTerminal != now.IsTerminal) Terminal += now.IsTerminal ? 1 : -1;
        }
    }

}
