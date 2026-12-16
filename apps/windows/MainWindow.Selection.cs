using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Documents;
using Microsoft.UI.Xaml.Input;
using System.Runtime.CompilerServices;

namespace Markdownify;

public sealed partial class MainWindow : Window
{
    // ---------------------------------------------------------------
    // Reflow
    // ---------------------------------------------------------------
    private void SetReflowed(Job job, bool on)
    {
        job.Reflowed = on;
        job.Output = job.MaterializeRawOutput();
        InvalidatePreviewStream(job);
        if (on) ApplyReflowAsync(job);
        if (IsSelectedExpanded(job)) RefreshPreview();
        RefreshInspector();
    }

    private void ApplyReflowAsync(Job job)
    {
        var raw = job.MaterializeRawOutput();
        _ = Task.Run(() =>
        {
            string reflowed;
            try { reflowed = CoreBridge.Reflow(raw); }
            catch (Exception) { return; }
            DispatcherQueue.TryEnqueue(() =>
            {
                if (job.Reflowed && job.MaterializeRawOutput() == raw)
                {
                    job.Output = reflowed;
                    InvalidatePreviewStream(job);
                    if (IsSelectedExpanded(job)) RefreshPreview();
                    RefreshInspector();
                }
            });
        });
    }

    private void ReflowToggle_Toggled(object sender, RoutedEventArgs e)
    {
        if (_syncingReflow) return;
        var targets = ExpandSelection();
        foreach (var job in targets)
            SetReflowed(job, ReflowToggle.IsChecked == true);
    }

    // ---------------------------------------------------------------
    // Selection / visible list / search
    // ---------------------------------------------------------------
    private List<Job> ChildrenExpanded(Job job) =>
        job.IsFolder ? ChildrenOf(job) : new List<Job> { job };

    private List<Job> ExpandSelection()
    {
        var result = new List<Job>();
        foreach (var job in _selection)
            result.AddRange(ChildrenExpanded(job));
        return result;
    }

    private List<Job> TargetsFor(Job clicked)
    {
        if (_selection.Contains(clicked)) return ExpandSelection();
        return ChildrenExpanded(clicked);
    }

    private List<Job> VisibleJobs()
    {
        var query = SearchBox.Text.Trim();
        bool Matches(Job j) =>
            query.Length == 0
            || j.Name.Contains(query, StringComparison.OrdinalIgnoreCase)
            || (j.RelName?.Contains(query, StringComparison.OrdinalIgnoreCase) ?? false);

        var result = new List<Job>();
        foreach (var job in _jobs)
        {
            if (job.IsFolder)
            {
                var kids = ChildrenOf(job);
                if (query.Length == 0 || Matches(job))
                {
                    result.Add(job);
                    // Collapsed folders hide their children unless a
                    // search is filtering the list.
                    if (query.Length > 0 || job.IsExpanded) result.AddRange(kids);
                }
                else
                {
                    var matching = kids.Where(Matches).ToList();
                    if (matching.Count > 0)
                    {
                        result.Add(job);
                        result.AddRange(matching);
                    }
                }
            }
            else if (job.ParentFolderId != null)
            {
                if (FolderOf(job) == null && Matches(job)) result.Add(job);
            }
            else if (Matches(job))
            {
                result.Add(job);
            }
        }
        return result;
    }

    private void FolderChevron_Tapped(object sender, TappedRoutedEventArgs e)
    {
        if ((sender as FrameworkElement)?.DataContext is not Job job || !job.IsFolder) return;
        e.Handled = true;
        job.IsExpanded = !job.IsExpanded;
        RefreshVisibleJobs();
    }

    private void ScrollToEnd()
    {
        if (JobList.Items.Count > 0)
            JobList.ScrollIntoView(JobList.Items[^1]);
    }

    private void RefreshVisibleJobs()
    {
        var keep = _selection.ToList();
        var hadSelection = keep.Count > 0 || _selected != null;
        var visible = VisibleJobs();
        var visibleSet = visible.ToHashSet();
        var restore = keep.Where(visibleSet.Contains).ToList();
        // Replacing ItemsSource and restoring the selection item by item
        // raises SelectionChanged for every entry; each one would rerun
        // ApplySelection (and the combined preview). Restore silently and
        // apply once at the end.
        _suppressSelection = true;
        try
        {
            JobList.ItemsSource = visible;
            if (restore.Count > 0)
            {
                JobList.SelectedItems.Clear();
                foreach (var j in restore) JobList.SelectedItems.Add(j);
                _selection.Clear();
                _selection.AddRange(restore);
                _selected = restore[0];
            }
            else
            {
                // The suppressed event would have cleared these.
                _selection.Clear();
                _selected = null;
            }
        }
        finally
        {
            _suppressSelection = false;
        }
        // One rebuild for the whole restore (the events were suppressed).
        // No selection before or after: nothing to rebuild.
        if (restore.Count > 0 || hadSelection) ApplySelection();
    }

    private void SearchBox_TextChanged(object sender, TextChangedEventArgs e)
    {
        _selection.Clear();
        _selected = null;
        _suppressSelection = true;
        try { JobList.SelectedItems.Clear(); }
        finally { _suppressSelection = false; }
        RefreshVisibleJobs();
        ApplySelection();
    }

    private void SearchAccelerator_Invoked(KeyboardAccelerator sender, KeyboardAcceleratorInvokedEventArgs args)
    {
        args.Handled = true;
        if (!MainSplitView.IsPaneOpen) MainSplitView.IsPaneOpen = true;
        SearchBox.Focus(FocusState.Programmatic);
    }

    private void SelectAll_Click(object sender, RoutedEventArgs e)
    {
        // One native selection update instead of N SelectedItems.Add
        // calls, each of which would re-run ApplySelection and the
        // combined preview.
        JobList.SelectAll();
    }

    private void JobList_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_suppressSelection) return;
        _selection.Clear();
        foreach (var item in JobList.SelectedItems)
            if (item is Job job) _selection.Add(job);
        _selected = _selection.FirstOrDefault();
        ApplySelection();
    }

    private void Select(Job job)
    {
        _selected = job;
        _selection.Clear();
        _selection.Add(job);
        // The item collection is already the visible list: no Cast/enumerator
        // allocation just to test membership.
        _suppressSelection = true;
        try
        {
            if (JobList.Items.Contains(job))
            {
                JobList.SelectedItems.Clear();
                JobList.SelectedItems.Add(job);
            }
        }
        finally
        {
            _suppressSelection = false;
        }
        ApplySelection();
    }

    private void ApplySelection()
    {
        var expanded = ExpandSelection();
        var has = expanded.Count > 0 || _selected != null;
        PageActions.Visibility = has ? Visibility.Visible : Visibility.Collapsed;
        SaveButton.IsEnabled = has;

        _syncingReflow = true;
        ReflowToggle.IsChecked = _selected?.Reflowed ?? false;
        _syncingReflow = false;

        // Window.Title (taskbar / Alt-Tab) shows the selection; the
        // visible filename/metadata goes to the titlebar
        // (UpdateDetailTitle), keeping the preview plane flush.
        var titleText = _selection.Count switch
        {
            0 => "Markdownify",
            1 => _selected?.DisplayName.Trim() ?? "",
            _ => $"{_selection.Count} items selected",
        };
        if (string.IsNullOrWhiteSpace(titleText)) titleText = "Markdownify";
        Title = titleText;
        UpdateDetailTitle();

        if (_selected != null) ShowStatus(_selected);
        else StatusBar.IsOpen = false;

        UpdatePauseButtons();
        // User-driven selection: bring running jobs' snapshots up to date
        // so the preview, inspector and copy see the current stream (the
        // per-batch path only materializes at the preview cadence).
        foreach (var job in expanded)
            if (job.IsRunning) job.Output = job.MaterializeRawOutput();
        RefreshPreview();
        RefreshInspector();
        RefreshPill();
    }

    // Selected document header for the titlebar (DocTitleText/DocMetaText):
    // the filename alone for a single file (type/size live in the
    // inspector), "Folder · N files" for a folder, and "N items selected"
    // for a multi-selection. Hidden when nothing is selected (empty state
    // owns that area); the preview plane stays flush with no title row.
    private void UpdateDetailTitle()
    {
        if (_selection.Count == 0 || _selected == null)
        {
            DocTitleText.Text = "";
            DocMetaText.Text = "";
            return;
        }

        string name;
        string meta;
        if (_selection.Count > 1)
        {
            name = $"{_selection.Count} items selected";
            var expanded = ExpandSelection();
            meta = expanded.Count == _selection.Count
                ? ""
                : $"{expanded.Count} files";
        }
        else if (_selected.IsFolder)
        {
            name = _selected.DisplayName.Trim();
            var kids = ChildrenOf(_selected);
            meta = $"Folder · {kids.Count} files";
        }
        else
        {
            name = _selected.DisplayName.Trim();
            // No file type/size here: the inspector's file info has it.
            meta = "";
        }
        if (string.IsNullOrWhiteSpace(name)) name = _selected.Name;

        // Titlebar carries the selected document; the preview plane stays
        // flush with no title row.
        DocTitleText.Text = name;
        DocMetaText.Text = meta;
    }

    /// Errors only: a permanent "(i) <file> Done" banner is noise the
    /// row status + progress pill already cover.
    private void ShowStatus(Job job, bool isError = false)
    {
        if (!ReferenceEquals(job, _selected) && !_selection.Contains(job)) return;
        if (!isError && !job.IsError)
        {
            StatusBar.IsOpen = false;
            return;
        }
        StatusBar.Title = job.Name;
        StatusBar.Message = job.Status;
        StatusBar.Severity = InfoBarSeverity.Error;
        StatusBar.IsOpen = true;
    }

    // ---------------------------------------------------------------
    // Preview
    // ---------------------------------------------------------------
    private static string CombinedText(IEnumerable<Job> jobs) =>
        string.Join("\n\n---\n\n", jobs.Select(j => $"## {j.Name}\n\n{j.Output}"));
}
