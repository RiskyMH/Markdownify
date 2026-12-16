using Microsoft.UI.Xaml.Media;
using System.Collections.ObjectModel;
using System.Collections.Specialized;
using System.ComponentModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using System.Runtime.CompilerServices;

namespace Markdownify;

public sealed partial class MainWindow : Window
{
    private readonly ObservableCollection<Job> _jobs = new();
    // O(1) lookups maintained next to _jobs (see Jobs_CollectionChanged):
    // core id -> job for event routing, id -> job and folder -> children
    // for the list/status rebuilds.
    private readonly Dictionary<ulong, Job> _jobsByCoreId = new();
    private readonly Dictionary<Guid, Job> _jobsById = new();
    private readonly Dictionary<Guid, List<Job>> _childrenByFolder = new();
    private readonly Dictionary<Job, ChildFlags> _childFlags = new();
    private readonly Dictionary<Guid, FolderStats> _folderStats = new();
    // Approximate retained output size for the byte cap in PruneFinishedGroups.
    private long _retainedOutputBytes;
    private readonly List<Job> _selection = new();
    private Job? _selected;
    // True while ItemsSource/SelectedItems are updated programmatically:
    // SelectionChanged must not rerun ApplySelection per restored item.
    private bool _suppressSelection;
    private bool _syncingSettings;
    private bool _syncingReflow;
    private int _inspLoadSeq;
    private string? _inspPreviewKey;
    // Incrementally maintained from Job.IsRunning so the per-batch busy
    // check is O(1) instead of scanning every job.
    private int _runningJobCount;
    // Last refresh time of the O(selection) pill/inspector chrome.
    private DateTime _lastChromeSync = DateTime.MinValue;

    // ---------------------------------------------------------------
    // Construction / settings
    // ---------------------------------------------------------------
    public MainWindow()
    {
        InitializeComponent();
        // Running-job count (BusyRing) is maintained as jobs come and go
        // and as IsRunning flips, instead of rescanning the list per batch.
        _jobs.CollectionChanged += Jobs_CollectionChanged;
        // Closing the window stops the event sink and every core job.
        Closed += (_, _) => ShutdownJobs();
        // One process-wide push sink for all jobs: batches hop to this
        // UI thread and are routed by core id (MainWindow.Poll.cs).
        RegisterCoreEvents();
        // TitleBar owns the custom title-bar area; Mica behind the shell.
        ExtendsContentIntoTitleBar = true;
        SystemBackdrop = new MicaBackdrop();
        SetTitleBar(AppTitleBar);
        // Caption buttons (- [] x) fill the titlebar height instead of
        // sitting as a small inset strip.
        AppWindow.TitleBar.PreferredHeightOption = Microsoft.UI.Windowing.TitleBarHeightOption.Tall;
        // Caption button colors don't follow a live theme switch on their
        // own (unpackaged WinUI), so reapply them whenever the theme flips.
        RootGrid.ActualThemeChanged += (_, _) => ApplyTitleBarTheme();
        ApplyTitleBarTheme();
        // The add zone spans the sidebar width while the pane is open and
        // collapses next to the hamburger while it is closed.
        MainSplitView.RegisterPropertyChangedCallback(
            SplitView.IsPaneOpenProperty, (_, _) => UpdateAddButtonPlacement());
        LoadAndApplySettings();
        SweepTempDrops();
        RefreshVisibleJobs();
        UpdateAddButtonPlacement();
    }

    private void Jobs_CollectionChanged(object? sender, NotifyCollectionChangedEventArgs e)
    {
        if (e.Action == NotifyCollectionChangedAction.Reset)
        {
            // No Reset path exists today (the list is only added to and
            // removed from item-wise); recompute defensively.
            _runningJobCount = 0;
            _jobsByCoreId.Clear();
            _jobsById.Clear();
            _childrenByFolder.Clear();
            _childFlags.Clear();
            _folderStats.Clear();
            _retainedOutputBytes = 0;
            foreach (var job in _jobs)
            {
                job.PropertyChanged -= Job_PropertyChanged;
                job.PropertyChanged += Job_PropertyChanged;
                IndexJob(job);
                if (job.IsRunning) _runningJobCount++;
            }
            UpdateBusyRing();
            return;
        }
        if (e.OldItems != null)
            foreach (Job job in e.OldItems) DetachJob(job);
        if (e.NewItems != null)
            foreach (Job job in e.NewItems) AttachJob(job);
        UpdateBusyRing();
    }

    private void AttachJob(Job job)
    {
        job.PropertyChanged += Job_PropertyChanged;
        IndexJob(job);
        if (job.IsRunning) _runningJobCount++;
    }

    /// <summary>Adds one job to the lookup/counter indexes (no subscriptions).</summary>
    private void IndexJob(Job job)
    {
        _jobsById[job.Id] = job;
        if (job.CoreJobId is { } cid) _jobsByCoreId[cid] = job;
        if (job.IsFolder) _folderStats[job.Id] = new FolderStats();
        if (job.ParentFolderId is { } parentId)
        {
            if (!_childrenByFolder.TryGetValue(parentId, out var kids))
                _childrenByFolder[parentId] = kids = new List<Job>();
            kids.Add(job);
            var flags = ChildFlags.Of(job);
            _childFlags[job] = flags;
            if (_folderStats.TryGetValue(parentId, out var stats)) stats.Add(flags);
        }
        _retainedOutputBytes += job.Output.Length;
        job.TrackedOutputLength = job.Output.Length;
    }

    private void DetachJob(Job job)
    {
        job.PropertyChanged -= Job_PropertyChanged;
        if (_jobsById.TryGetValue(job.Id, out var indexed) && ReferenceEquals(indexed, job))
            _jobsById.Remove(job.Id);
        if (job.CoreJobId is { } cid
            && _jobsByCoreId.TryGetValue(cid, out var coreJob)
            && ReferenceEquals(coreJob, job))
            _jobsByCoreId.Remove(cid);
        if (job.ParentFolderId is { } parentId)
        {
            if (_childrenByFolder.TryGetValue(parentId, out var kids))
            {
                kids.Remove(job);
                if (kids.Count == 0) _childrenByFolder.Remove(parentId);
            }
            if (_childFlags.Remove(job, out var flags)
                && _folderStats.TryGetValue(parentId, out var stats))
                stats.Remove(flags);
        }
        if (job.IsFolder)
        {
            _folderStats.Remove(job.Id);
            _childrenByFolder.Remove(job.Id);
        }
        _retainedOutputBytes -= job.TrackedOutputLength;
        job.TrackedOutputLength = 0;
        if (job.IsRunning) _runningJobCount--;
    }

    private void Job_PropertyChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (sender is not Job job) return;
        switch (e.PropertyName)
        {
            case nameof(Job.IsRunning):
                _runningJobCount += job.IsRunning ? 1 : -1;
                UpdateBusyRing();
                UpdateFolderCounters(job);
                break;
            case nameof(Job.PendingStart):
            case nameof(Job.IsPaused):
            case nameof(Job.IsError):
            case nameof(Job.IsSkipped):
                UpdateFolderCounters(job);
                break;
            case nameof(Job.Output):
                _retainedOutputBytes += job.Output.Length - job.TrackedOutputLength;
                job.TrackedOutputLength = job.Output.Length;
                break;
        }
    }

    /// <summary>Applies one child property change to its folder's counters.</summary>
    private void UpdateFolderCounters(Job job)
    {
        if (job.ParentFolderId is not { } parentId) return;
        if (!_childFlags.TryGetValue(job, out var old)) return;
        var now = ChildFlags.Of(job);
        _childFlags[job] = now;
        if (_folderStats.TryGetValue(parentId, out var stats)) stats.Update(old, now);
        if (_jobsById.TryGetValue(parentId, out var folder) && folder.IsFolder)
            UpdateFolderStatus(folder);
    }

    private void UpdateBusyRing() => BusyRing.IsActive = _runningJobCount > 0;

    private void UpdateAddButtonPlacement()
    {
        // Pane open: the add zone spans the sidebar width so the button
        // lines up with the sidebar's edge. Pane closed: the zone
        // collapses and the button sits right next to the hamburger.
        AddZone.Width = MainSplitView.IsPaneOpen ? MainSplitView.OpenPaneLength : double.NaN;
        // Closed: the spacer column keeps a small draggable gap
        // between the hamburger and the add button.
        AddSpacerColumn.Width = MainSplitView.IsPaneOpen
            ? new GridLength(1, GridUnitType.Star)
            : new GridLength(8);
        UpdateMainCardCorners();
    }

    /// <summary>
    /// Caption buttons (- [] x): PreferredTheme follows the root theme
    /// (reapplied on theme change because the system colors otherwise
    /// stick to the launch theme).
    /// </summary>
    private void ApplyTitleBarTheme()
    {
        AppWindow.TitleBar.PreferredTheme = RootGrid.ActualTheme == ElementTheme.Dark
            ? Microsoft.UI.Windowing.TitleBarTheme.Dark
            : Microsoft.UI.Windowing.TitleBarTheme.Light;
    }

    private IntPtr WindowHandle() => WinRT.Interop.WindowNative.GetWindowHandle(this);

    private void InitPicker(object picker) =>
        WinRT.Interop.InitializeWithWindow.Initialize(picker, WindowHandle());

    private void PaneToggleButton_Click(object sender, RoutedEventArgs e) =>
        MainSplitView.IsPaneOpen = !MainSplitView.IsPaneOpen;
}
