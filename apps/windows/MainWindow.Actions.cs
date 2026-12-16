using System.Diagnostics;
using System.Net.Http;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Windows.ApplicationModel.DataTransfer;
using Windows.Graphics.Imaging;
using Windows.Storage;
using Windows.Storage.Pickers;
using Windows.System;
using System.Runtime.CompilerServices;

namespace Markdownify;

public sealed partial class MainWindow : Window
{
    /// <summary>Finished top-level entries kept in the session list.</summary>
    private const int MaxRetainedFinishedGroups = 100;

    /// <summary>Approximate cap on the Markdown text those entries retain.</summary>
    private const long MaxRetainedOutputBytes = 256L * 1024 * 1024;

    // ---------------------------------------------------------------
    // Save / export / copy (Markdown only — no asset sidecars)
    // ---------------------------------------------------------------
    private async Task SaveJobsAsync(List<Job> targets)
    {
        var jobs = targets.Where(j => !j.IsSkipped && !j.IsError).ToList();
        if (jobs.Count == 0) jobs = targets;
        if (jobs.Count == 0) return;
        // Same as the open pickers: the shell picker needs the window in
        // the foreground.
        Activate();

        if (jobs.Count == 1 && !jobs[0].IsFolder)
        {
            var job = jobs[0];
            var picker = new FileSavePicker();
            picker.FileTypeChoices.Add("Markdown", new List<string> { ".md" });
            picker.SuggestedFileName = System.IO.Path.ChangeExtension(job.Name, ".md");
            InitPicker(picker);
            var file = await picker.PickSaveFileAsync();
            if (file == null) return;
            await FileIO.WriteTextAsync(file, job.Output);
            job.Status = "Saved";
            if (ReferenceEquals(job, _selected)) { ApplySelection(); ShowStatus(job); }
            return;
        }

        var folderPicker = new FolderPicker();
        folderPicker.FileTypeFilter.Add("*");
        InitPicker(folderPicker);
        var folder = await folderPicker.PickSingleFolderAsync();
        if (folder == null) return;

        foreach (var job in jobs)
        {
            var destDir = folder;
            if (!string.IsNullOrEmpty(job.RelName) && job.ParentFolderId != null)
            {
                var segments = job.RelName!.Split('/', '\\');
                for (var i = 0; i < segments.Length - 1; i++)
                {
                    if (segments[i].Length == 0) continue;
                    destDir = await destDir.CreateFolderAsync(segments[i], CreationCollisionOption.OpenIfExists);
                }
            }
            var stem = System.IO.Path.GetFileNameWithoutExtension(job.Name);
            var mdFile = await destDir.CreateFileAsync($"{stem}.md", CreationCollisionOption.GenerateUniqueName);
            await FileIO.WriteTextAsync(mdFile, job.Output);
            job.Status = "Saved";
        }
        ApplySelection();
    }

    private async void SaveButton_Click(object sender, RoutedEventArgs e)
    {
        try
        {
            await SaveJobsAsync(ExpandSelection());
        }
        catch (Exception ex)
        {
            ReportActionError("Save failed", ex);
        }
    }

    private void CopyButton_Click(object sender, RoutedEventArgs e)
    {
        var targets = ExpandSelection();
        var text = targets.Count <= 1 ? (targets.FirstOrDefault()?.Output ?? "") : CombinedText(targets);
        CopyToClipboard(text);
    }

    /// <summary>
    /// Copies text and keeps it on the clipboard after the app exits.
    /// SetContent throws (COMException) while another app holds the
    /// clipboard, so failures are reported instead of crashing.
    /// </summary>
    private bool CopyToClipboard(string text)
    {
        try
        {
            var package = new DataPackage();
            package.SetText(text ?? "");
            Clipboard.SetContent(package);
            Clipboard.Flush();
            return true;
        }
        catch (Exception ex)
        {
            ReportActionError("Copy failed", ex);
            return false;
        }
    }

    private void RemoveButton_Click(object sender, RoutedEventArgs e)
    {
        RemoveJobs(ExpandWithChildren(_selection));
    }

    // ---------------------------------------------------------------
    // Row context menu
    // ---------------------------------------------------------------
    private Job? JobFromSender(object sender) =>
        (sender as FrameworkElement)?.DataContext as Job;

    private void JobContextCopy_Click(object sender, RoutedEventArgs e)
    {
        if (JobFromSender(sender) is not { } job) return;
        var targets = TargetsFor(job);
        var text = targets.Count <= 1 ? (targets.FirstOrDefault()?.Output ?? "") : CombinedText(targets);
        CopyToClipboard(text);
    }

    private async void JobContextSave_Click(object sender, RoutedEventArgs e)
    {
        if (JobFromSender(sender) is not { } job) return;
        try
        {
            await SaveJobsAsync(TargetsFor(job));
        }
        catch (Exception ex)
        {
            ReportActionError("Save failed", ex);
        }
    }

    private void JobContextReflow_Click(object sender, RoutedEventArgs e)
    {
        if (JobFromSender(sender) is not { } job) return;
        var targets = TargetsFor(job);
        var on = !(targets.FirstOrDefault()?.Reflowed ?? false);
        foreach (var t in targets) SetReflowed(t, on);
        if (_selected != null)
        {
            _syncingReflow = true;
            ReflowToggle.IsChecked = _selected.Reflowed;
            _syncingReflow = false;
        }
    }

    private async void JobContextReveal_Click(object sender, RoutedEventArgs e)
    {
        if (JobFromSender(sender) is not { } job) return;
        try
        {
            await RevealPathAsync(job.Path, job.IsFolder);
        }
        catch (Exception ex)
        {
            ReportActionError("Reveal failed", ex);
        }
    }

    private async Task RevealPathAsync(string path, bool isFolder)
    {
        try
        {
            using var process = Process.Start(new ProcessStartInfo("explorer.exe", $"/select,\"{path}\"")
            {
                UseShellExecute = true,
            });
            return;
        }
        catch (Exception) { /* Explorer unavailable: fall back to the shell launcher. */ }
        try
        {
            if (isFolder)
            {
                var folder = await StorageFolder.GetFolderFromPathAsync(path);
                await Launcher.LaunchFolderAsync(folder);
            }
            else
            {
                var parent = System.IO.Path.GetDirectoryName(path);
                if (parent == null) return;
                var folder = await StorageFolder.GetFolderFromPathAsync(parent);
                await Launcher.LaunchFolderAsync(folder);
            }
        }
        catch (Exception ex)
        {
            ReportActionError("Reveal failed", ex);
        }
    }

    // The row menu labels describe what the action will do to the current
    // target set (selection-aware), and pause/resume appears only when it
    // applies.
    private void JobContextMenu_Opening(object sender, object e)
    {
        if (sender is not MenuFlyout flyout) return;
        MenuFlyoutItem? Item(string tag) =>
            flyout.Items.OfType<MenuFlyoutItem>().FirstOrDefault(i => i.Tag as string == tag);
        var pause = Item("pause");
        if (pause is null) return;
        if (pause.DataContext is not Job job)
        {
            // No row context: never leave the pause entry visible.
            pause.Visibility = Visibility.Collapsed;
            return;
        }
        var targets = TargetsFor(job);
        // A folder row counts as active/paused through its own rollup too:
        // folders expand to children above, but a paused folder with no
        // paused child must still offer Resume, and a finished folder must
        // never offer Pause.
        var anyActive = (job.IsRunning && !job.IsPaused)
            || targets.Any(t => (t.IsRunning || t.PendingStart) && !t.IsPaused);
        var anyPaused = job.IsPaused || targets.Any(t => t.IsPaused);
        var single = targets.Count == 1;

        if (Item("copy") is { } copy)
            copy.Text = targets.Count > 1 ? $"Copy {targets.Count} Markdown files" : "Copy Markdown";
        if (Item("save") is { } save)
            save.Text = targets.Count > 1 || job.IsFolder ? "Export to folder…" : "Save Markdown…";
        if (Item("reflow") is { } reflow)
            reflow.Text = job.Reflowed ? "Restore original" : "Reflow";
        if (Item("remove") is { } remove)
            remove.Text = job.IsFolder && single ? "Remove folder"
                : targets.Count > 1 ? $"Remove {targets.Count} items" : "Remove";

        pause.Text = anyActive
            ? (single ? (job.IsCheckpointable ? "Pause" : "Stop") : "Pause all")
            : (single ? (job.IsCheckpointable ? "Resume" : "Restart") : "Resume all");
        pause.Icon = new SymbolIcon { Symbol = anyActive ? Symbol.Pause : Symbol.Play };
        pause.Visibility = anyActive || anyPaused ? Visibility.Visible : Visibility.Collapsed;
    }

    private void JobContextPause_Click(object sender, RoutedEventArgs e)
    {
        if (JobFromSender(sender) is not { } job) return;
        var targets = _selection.Contains(job) ? _selection.ToList() : new List<Job> { job };
        var anyActive = targets.Any(t => (t.IsRunning || t.PendingStart) && !t.IsPaused)
            || targets.Where(t => t.IsFolder).SelectMany(ChildrenOf).Any(c => (c.IsRunning || c.PendingStart) && !c.IsPaused);
        foreach (var t in targets)
        {
            if (anyActive) PauseJob(t); else ResumeJob(t);
        }
        ApplySelection();
    }

    private List<Job> RemoveTargetsFor(Job clicked) =>
        ExpandWithChildren(_selection.Contains(clicked) ? _selection.ToList() : new List<Job> { clicked });

    /// <summary>
    /// The roots plus every folder's children, de-duplicated: what a
    /// removal (or export) of <paramref name="roots"/> acts on.
    /// </summary>
    private List<Job> ExpandWithChildren(IEnumerable<Job> roots)
    {
        var result = new List<Job>();
        foreach (var root in roots)
        {
            result.Add(root);
            if (root.IsFolder) result.AddRange(ChildrenOf(root));
        }
        return result.Distinct().ToList();
    }

    private void RemoveJobs(List<Job> targets)
    {
        foreach (var job in targets)
        {
            if (job.CoreJobId is { } cid)
            {
                try { CoreBridge.Cancel(cid); CoreBridge.Forget(cid); } catch (Exception) { }
            }
            CleanupTempSource(job);
            _jobs.Remove(job);
            _selection.Remove(job);
        }
        // Removing a child changes its folder's counts: update each
        // affected folder once (a bulk remove would otherwise recurse
        // the whole list per child).
        foreach (var parentId in targets.Select(t => t.ParentFolderId).OfType<Guid>().Distinct())
        {
            if (!_jobsById.TryGetValue(parentId, out var parent) || !parent.IsFolder) continue;
            // A removed running child frees a slot for a queued sibling.
            PumpFolder(parent);
            UpdateFolderStatus(parent);
        }
        _selected = _selection.FirstOrDefault();
        RefreshVisibleJobs();
        ApplySelection();
    }

    /// <summary>
    /// Job history is kept for the session, so bound it: once more than
    /// <see cref="MaxRetainedFinishedGroups"/> finished top-level entries
    /// are retained, drop the oldest ones. A folder counts as one entry
    /// with its children, and anything selected is never pruned. Results
    /// the user wants to keep are saved to disk, not held in memory.
    /// </summary>
    private void PruneFinishedGroups()
    {
        // Each finished group holds at least one job, so under both caps
        // nothing can be pruned: skip the O(n) group rebuild entirely.
        if (_jobs.Count <= MaxRetainedFinishedGroups && _retainedOutputBytes <= MaxRetainedOutputBytes)
            return;

        var children = new Dictionary<Guid, List<Job>>();
        var folderIds = new HashSet<Guid>();
        foreach (var job in _jobs)
        {
            if (job.IsFolder) folderIds.Add(job.Id);
            if (job.ParentFolderId is not { } parent) continue;
            if (!children.TryGetValue(parent, out var list)) children[parent] = list = new List<Job>();
            list.Add(job);
        }

        var finished = new List<List<Job>>();
        foreach (var job in _jobs)
        {
            var parentId = job.ParentFolderId;
            List<Job> group;
            if (parentId == null)
            {
                group = new List<Job> { job };
                if (job.IsFolder && children.TryGetValue(job.Id, out var kids)) group.AddRange(kids);
            }
            else if (!folderIds.Contains(parentId.Value))
            {
                // Child whose folder was already removed: treat it as
                // its own entry so it can still be pruned.
                group = new List<Job> { job };
            }
            else
            {
                continue;
            }
            if (group.Any(j => j.IsRunning || j.PendingStart || j.IsPaused)) continue;
            if (group.Any(j => _selection.Contains(j) || ReferenceEquals(j, _selected))) continue;
            finished.Add(group);
        }

        if (finished.Count <= MaxRetainedFinishedGroups && _retainedOutputBytes <= MaxRetainedOutputBytes)
            return;
        // Two caps: entry count and retained text size. Drop the oldest
        // finished groups until both fit (selected groups are never in
        // `finished`, so a huge selected result stays).
        long bytes = finished.Sum(g => g.Sum(j => (long)j.Output.Length));
        var drop = new List<List<Job>>();
        foreach (var group in finished)
        {
            if (finished.Count - drop.Count <= MaxRetainedFinishedGroups
                && bytes <= MaxRetainedOutputBytes)
                break;
            drop.Add(group);
            bytes -= group.Sum(j => (long)j.Output.Length);
        }
        if (drop.Count == 0) return;
        var targets = drop.SelectMany(g => g).ToList();
        // Release the text before removing the rows: a long session must
        // not keep every converted file alive just because a few are big.
        foreach (var job in targets) job.ReleaseOutput();
        RemoveJobs(targets);
    }

    private void JobContextRemove_Click(object sender, RoutedEventArgs e)
    {
        if (JobFromSender(sender) is not { } job) return;
        RemoveJobs(RemoveTargetsFor(job));
    }

    private void JobList_KeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key is VirtualKey.Delete or VirtualKey.Back)
        {
            e.Handled = true;
            RemoveJobs(ExpandWithChildren(_selection));
        }
    }

    private async void JobList_DoubleTapped(object sender, DoubleTappedRoutedEventArgs e)
    {
        var job = JobList.SelectedItem as Job ?? _selected;
        if (job == null) return;
        try
        {
            if (job.IsFolder)
            {
                var folder = await StorageFolder.GetFolderFromPathAsync(job.Path);
                await Launcher.LaunchFolderAsync(folder);
            }
            else
            {
                var file = await StorageFile.GetFileFromPathAsync(job.Path);
                await Launcher.LaunchFileAsync(file);
            }
        }
        catch (Exception ex)
        {
            ReportActionError("Open failed", ex);
        }
    }

    private void RootGrid_KeyDown(object sender, KeyRoutedEventArgs e)
    {
        // Ctrl+V is handled by the PasteAccelerator on RootGrid (which
        // does not fire while editing text); Delete is handled above.
        if (e.Key == VirtualKey.Escape && SettingsScrim.Visibility == Visibility.Visible)
        {
            e.Handled = true;
            HideSettingsOverlay();
        }
    }

    private async void PasteAccelerator_Invoked(KeyboardAccelerator sender, KeyboardAcceleratorInvokedEventArgs args)
    {
        args.Handled = true;
        await IngestDataViewAsync(Clipboard.GetContent(), fromPaste: true);
    }

    // ---------------------------------------------------------------
    // Drop / paste ingestion
    // ---------------------------------------------------------------
    private void EditorGrid_DragOver(object sender, DragEventArgs e)
    {
        // Accept exactly what IngestDataViewAsync can consume, and say
        // so in the drag UI; anything else keeps the no-entry cursor.
        var view = e.DataView;
        var accepts = view.Contains(StandardDataFormats.StorageItems)
            || view.Contains(StandardDataFormats.Html)
            || view.Contains(StandardDataFormats.Bitmap)
            || view.Contains(StandardDataFormats.Text);
        e.AcceptedOperation = accepts ? DataPackageOperation.Copy : DataPackageOperation.None;
        if (accepts)
        {
            e.DragUIOverride.Caption = "Convert to Markdown";
            e.DragUIOverride.IsCaptionVisible = true;
        }
    }

    private async void EditorGrid_Drop(object sender, DragEventArgs e)
    {
        await IngestDataViewAsync(e.DataView, fromPaste: false);
    }

    private async Task IngestDataViewAsync(DataPackageView view, bool fromPaste)
    {
        try
        {
            if (view.Contains(StandardDataFormats.StorageItems))
            {
                var items = await view.GetStorageItemsAsync();
                // One list refresh/selection for the whole drop instead of
                // one per file (RefreshVisibleJobs rebuilds the list).
                Job? last = null;
                var deferredFiles = false;
                foreach (var item in items)
                {
                    if (item is StorageFile file)
                    {
                        last = StartFileJob(file.Path, deferUi: true);
                        deferredFiles = true;
                    }
                    else if (item is StorageFolder folder)
                    {
                        last = await ImportFolderAsync(folder.Path, folder.Name);
                    }
                }
                if (deferredFiles && last != null)
                {
                    PruneFinishedGroups();
                    RefreshVisibleJobs();
                    Select(last);
                    ScrollToEnd();
                }
                return;
            }
            if (view.Contains(StandardDataFormats.Html))
            {
                var html = await view.GetHtmlFormatAsync();
                if (!string.IsNullOrWhiteSpace(html))
                    StartTempContentJob(html, ".html");
                return;
            }
            if (view.Contains(StandardDataFormats.Bitmap))
            {
                if (await TryIngestBitmapAsync(view)) return;
            }
            if (view.Contains(StandardDataFormats.Text))
            {
                var text = await view.GetTextAsync();
                await IngestTextAsync(text, fromDrop: !fromPaste);
            }
        }
        catch (Exception ex)
        {
            ReportActionError("Import failed", ex);
        }
    }

    private async Task<bool> TryIngestBitmapAsync(DataPackageView view)
    {
        try
        {
            var bmpRef = await view.GetBitmapAsync();
            using var stream = await bmpRef.OpenReadAsync();
            var decoder = await BitmapDecoder.CreateAsync(stream);
            using var bitmap = await decoder.GetSoftwareBitmapAsync();
            var path = TempPath(".png");
            using (var fileStream = new System.IO.FileStream(path, System.IO.FileMode.Create, System.IO.FileAccess.Write))
            using (var randomAccess = fileStream.AsRandomAccessStream())
            {
                var encoder = await BitmapEncoder.CreateAsync(BitmapEncoder.PngEncoderId, randomAccess);
                encoder.SetSoftwareBitmap(bitmap);
                await encoder.FlushAsync();
            }
            StartFileJob(path, isTemp: true);
            return true;
        }
        catch (Exception)
        {
            return false;
        }
    }

    /// <summary>
    /// Removes drop directories a previous run left behind (crash/kill:
    /// normal terminals delete their own GUID directory). Only directories
    /// untouched for a day are swept so a concurrently running instance's
    /// active drops are never deleted.
    /// </summary>
    private void SweepTempDrops()
    {
        try
        {
            var root = System.IO.Path.Combine(NativeData.TemporaryPath, "MarkdownifyDrops");
            if (!System.IO.Directory.Exists(root)) return;
            foreach (var dir in System.IO.Directory.EnumerateDirectories(root))
            {
                try
                {
                    if (DateTime.UtcNow - System.IO.Directory.GetLastWriteTimeUtc(dir)
                        < TimeSpan.FromDays(1)) continue;
                    System.IO.Directory.Delete(dir, recursive: true);
                }
                catch (Exception) { }
            }
        }
        catch (Exception) { /* settings/temp unavailable: nothing to sweep */ }
    }

    private string TempPath(string ext)
    {
        // Native unpackaged temp store (GetForUnpackaged TemporaryPath,
        // the GetTempPath2W-based per-app temp dir — see
        // MainWindow.Settings.cs). GetDefault()/Current would require
        // package identity, which this unpackaged app does not have.
        var dir = System.IO.Path.Combine(
            NativeData.TemporaryPath,
            "MarkdownifyDrops",
            Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(dir);
        return System.IO.Path.Combine(dir, $"drop{ext}");
    }

    private Job StartTempContentJob(string content, string ext)
    {
        var path = TempPath(ext);
        System.IO.File.WriteAllText(path, content);
        return StartFileJob(path, isTemp: true);
    }

    private async Task IngestTextAsync(string rawText, bool fromDrop)
    {
        var text = rawText.Trim();
        if (text.Length == 0) return;

        if (Uri.TryCreate(text, UriKind.Absolute, out var uri) &&
            (uri.Scheme == Uri.UriSchemeHttp || uri.Scheme == Uri.UriSchemeHttps))
        {
            try
            {
                using var client = new HttpClient();
                var bytes = await client.GetByteArrayAsync(uri);
                var ext = SniffExtension(bytes, uri);
                var path = TempPath(ext);
                await System.IO.File.WriteAllBytesAsync(path, bytes);
                StartFileJob(path, isTemp: true);
            }
            catch (Exception)
            {
                StartTempContentJob(text, ".txt");
            }
            return;
        }

        if (fromDrop)
        {
            StartTempContentJob(text, ".txt");
        }
        else if (System.IO.File.Exists(text))
        {
            StartFileJob(text);
        }
        // Paste of a plain sentence/page text is ignored by design.
    }

    private static string SniffExtension(byte[] bytes, Uri uri)
    {
        // HTML served under an image-looking URL extension.
        var i = 0;
        if (bytes.Length >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF) i = 3;
        while (i < bytes.Length && (bytes[i] == (byte)' ' || bytes[i] == (byte)'\t' ||
               bytes[i] == (byte)'\r' || bytes[i] == (byte)'\n')) i++;
        if (i < bytes.Length && bytes[i] == (byte)'<') return ".html";

        if (bytes.Length >= 8 && bytes[0] == 0x89 && bytes[1] == 0x50 && bytes[2] == 0x4E && bytes[3] == 0x47)
            return ".png";
        if (bytes.Length >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF)
            return ".jpg";
        if (bytes.Length >= 6 && bytes[0] == (byte)'G' && bytes[1] == (byte)'I' && bytes[2] == (byte)'F')
            return ".gif";
        if (bytes.Length >= 12 && bytes[0] == (byte)'R' && bytes[1] == (byte)'I' &&
            bytes[2] == (byte)'F' && bytes[3] == (byte)'F' &&
            bytes[8] == (byte)'W' && bytes[9] == (byte)'E' && bytes[10] == (byte)'B' && bytes[11] == (byte)'P')
            return ".webp";
        if (bytes.Length >= 4 &&
            ((bytes[0] == (byte)'I' && bytes[1] == (byte)'I' && bytes[2] == 0x2A && bytes[3] == 0x00) ||
             (bytes[0] == (byte)'M' && bytes[1] == (byte)'M' && bytes[2] == 0x00 && bytes[3] == 0x2A)))
            return ".tiff";

        var ext = System.IO.Path.GetExtension(uri.AbsolutePath).ToLowerInvariant();
        return ext.Length > 0 ? ext : ".html";
    }
}
