using System.ComponentModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Documents;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Data.Pdf;
using Windows.Media.Core;
using Windows.Media.Playback;
using Windows.Storage;
using Windows.Storage.Streams;
using System.Runtime.CompilerServices;

namespace Markdownify;

public sealed partial class MainWindow : Window
{
    private MediaPlayer? _inspPlayer;
    private MediaSource? _inspSource;
    // Running inspector slide, so a reopen can cancel a close still in
    // flight (its Completed must not then collapse the pane).
    private Storyboard? _inspectorStoryboard;
    // Inspector pane width (matches the XAML default).
    private const double InspectorWidth = 300;

    // Plain-preview streaming state: which job produced the text shown
    // and how much of it is already in the box. Lets a running job's sync
    // append only the new suffix instead of reassigning the whole
    // document.
    private Job? _previewStreamJob;
    // Length of _previewStreamJob's output already shown in PreviewPlain:
    // appending only the new suffix avoids StartsWith over the document.
    private int _previewStreamLength;
    // The box may normalize what it is given; only append when its Text
    // length matched the source after the last full set.
    private bool _previewStreamTrusted;

    // Above this many selected documents the stacked preview would lay out
    // every file up front, so the detail pane switches to the summary list
    // instead (same threshold as the macOS app).
    private const int PreviewSummaryThreshold = 8;

    // Plain text (no highlighting) above this length, and the cap on how
    // much of a document the highlighter walks.
    private const int PlainPreviewThreshold = 60000;
    private const int HighlightCharCap = 30000;

    // Heading font sizes for levels 1..6.
    private static readonly double[] HeadingSizes = { 22, 19, 17, 16, 15, 14 };

    // Jobs backing the summary list. Kept so the 250 ms preview cadence
    // does not reset the lazy list (and its scroll position): rows update
    // in place through INotifyPropertyChanged.
    private List<Job> _previewSummaryJobs = new();

    private void RefreshPreview()
    {
        var jobs = ExpandSelection();
        if (_selection.Count == 1 && _selected != null && _selected.IsFolder)
            jobs = new List<Job> { _selected };

        if (jobs.Count == 0)
        {
            HidePreviewSummary();
            PreviewRichScroll.Visibility = Visibility.Collapsed;
            PreviewPlain.Visibility = Visibility.Collapsed;
            // Hidden panes keep their content, so clear them explicitly.
            PreviewPlain.Text = "";
            _previewStreamJob = null;
            _previewStreamLength = 0;
            _previewStreamTrusted = false;
            PreviewParagraph.Inlines.Clear();
            // One empty state in the detail pane: the list's "No files yet"
            // when there are no jobs, the detail's "No file selected" when
            // jobs exist but none is selected.
            var noJobs = _jobs.Count == 0;
            EmptyStateNoFiles.Visibility = noJobs ? Visibility.Visible : Visibility.Collapsed;
            EmptyStateNoSelection.Visibility = noJobs ? Visibility.Collapsed : Visibility.Visible;
            EmptyState.Visibility = Visibility.Visible;
            return;
        }
        EmptyState.Visibility = Visibility.Collapsed;

        if (jobs.Count > 1)
        {
            PreviewRichScroll.Visibility = Visibility.Collapsed;
            if (jobs.Count > PreviewSummaryThreshold)
            {
                // Many files: laying out every document up front is
                // expensive. Show the count sentence plus a lazy row per
                // file; Copy/Save still act on the whole selection.
                PreviewPlain.Visibility = Visibility.Collapsed;
                ShowPreviewSummary(jobs);
            }
            else
            {
                HidePreviewSummary();
                PreviewPlain.Visibility = Visibility.Visible;
                SetPlainPreview(CombinedText(jobs), null);
            }
            return;
        }

        HidePreviewSummary();
        var job = jobs[0];
        // Output is materialized from the stream at the preview cadence
        // (MainWindow.Poll.cs) and on selection, so reading it here keeps
        // the reflowed text when a reflow finished mid-stream.
        var text = job.Output;
        if (job.IsRunning || text.Length > PlainPreviewThreshold || job.IsPlainTextSource)
        {
            PreviewRichScroll.Visibility = Visibility.Collapsed;
            PreviewPlain.Visibility = Visibility.Visible;
            SetPlainPreview(text, job.IsRunning ? job : null);
        }
        else
        {
            _previewStreamJob = null;
            _previewStreamLength = 0;
            _previewStreamTrusted = false;
            PreviewPlain.Visibility = Visibility.Collapsed;
            PreviewRichScroll.Visibility = Visibility.Visible;
            BuildHighlighted(text);
        }
    }

    /// <summary>
    /// Shows <paramref name="text"/> in the plain preview. While the same
    /// job streams and the text only grew, appends the suffix (a TextBox
    /// Text assignment copies the whole document); otherwise resets.
    /// </summary>
    private void SetPlainPreview(string text, Job? streamJob)
    {
        // The materialized length tracks what the box holds: the TextBox may
        // normalize the text it is given, so an append is only attempted
        // when the stream is still the same and the text only grew.
        if (streamJob != null
            // SelectedText is the append mechanism; a read-only TextBox
            // rejects it with E_ACCESSDENIED (process abort), so those
            // always take the full-set path below.
            && !PreviewPlain.IsReadOnly
            && _previewStreamTrusted
            && ReferenceEquals(_previewStreamJob, streamJob)
            && text.Length >= _previewStreamLength)
        {
            var suffix = text[_previewStreamLength..];
            if (suffix.Length > 0)
            {
                // Insert at the end, then restore the user's selection so
                // appending never steals it (offsets before the suffix
                // stay valid).
                var selStart = PreviewPlain.SelectionStart;
                var selLength = PreviewPlain.SelectionLength;
                PreviewPlain.SelectionStart = PreviewPlain.Text.Length;
                PreviewPlain.SelectionLength = 0;
                PreviewPlain.SelectedText = suffix;
                var max = PreviewPlain.Text.Length;
                if (max != text.Length)
                {
                    // The box rejected/normalized the insertion (read-only
                    // boxes differ across builds): fall back to a full set.
                    PreviewPlain.Text = text;
                    _previewStreamLength = PreviewPlain.Text.Length;
                    _previewStreamTrusted = _previewStreamLength == text.Length;
                    return;
                }
                _previewStreamLength = text.Length;
                PreviewPlain.SelectionStart = Math.Min(selStart, max);
                PreviewPlain.SelectionLength = Math.Min(selLength, max - PreviewPlain.SelectionStart);
            }
            return;
        }
        PreviewPlain.Text = text;
        _previewStreamJob = streamJob;
        _previewStreamLength = PreviewPlain.Text.Length;
        _previewStreamTrusted = _previewStreamLength == text.Length;
    }

    /// <summary>
    /// Shows the multi-selection summary: one count sentence plus a lazy
    /// row per selected file (kind icon, name, live subtitle, character
    /// count). The ItemsSource is replaced only when the selection itself
    /// changes; job properties update in place through
    /// INotifyPropertyChanged.
    /// </summary>
    private void ShowPreviewSummary(List<Job> jobs)
    {
        PreviewSummary.Visibility = Visibility.Visible;
        PreviewSummaryText.Text = $"{jobs.Count} files selected.";

        if (!SameJobs(_previewSummaryJobs, jobs))
        {
            _previewSummaryJobs = jobs;
            PreviewSummaryList.ItemsSource = jobs;
        }

        // The plain box is hidden: drop its text and streaming state.
        PreviewPlain.Text = "";
        _previewStreamJob = null;
        _previewStreamLength = 0;
        _previewStreamTrusted = false;
    }

    private void HidePreviewSummary()
    {
        if (PreviewSummary.Visibility == Visibility.Collapsed) return;
        PreviewSummary.Visibility = Visibility.Collapsed;
        PreviewSummaryText.Text = "";
        PreviewSummaryList.ItemsSource = null;
        _previewSummaryJobs.Clear();
    }

    private static bool SameJobs(List<Job> current, List<Job> next)
    {
        if (current.Count != next.Count) return false;
        for (var i = 0; i < current.Count; i++)
            if (!ReferenceEquals(current[i], next[i])) return false;
        return true;
    }

    /// <summary>
    /// Drops the append-only assumption for a job whose output was replaced
    /// (reflow): the next sync must set the whole text again.
    /// </summary>
    private void InvalidatePreviewStream(Job job)
    {
        if (!ReferenceEquals(_previewStreamJob, job)) return;
        _previewStreamJob = null;
        _previewStreamLength = 0;
        _previewStreamTrusted = false;
    }

    private static Brush? ThemeBrush(string key)
    {
        try
        {
            if (Application.Current.Resources.TryGetValue(key, out var v) && v is Brush b)
                return b;
        }
        catch (Exception) { }
        return null;
    }

    private void BuildHighlighted(string text)
    {
        var secondary = ThemeBrush("TextFillColorSecondaryBrush")
            ?? new SolidColorBrush(Microsoft.UI.Colors.Gray);
        var accent = ThemeBrush("AccentTextFillColorPrimaryBrush") ?? secondary;

        PreviewParagraph.Inlines.Clear();
        var head = text.Length > HighlightCharCap ? text[..HighlightCharCap] : text;
        var tail = text.Length > HighlightCharCap ? text[HighlightCharCap..] : null;

        var lines = head.Split('\n');
        var inFence = false;
        for (var i = 0; i < lines.Length; i++)
        {
            var line = lines[i];
            var lineBreakAfter = i < lines.Length - 1;

            if (line.TrimStart().StartsWith("```"))
            {
                inFence = !inFence;
                AddRun(line, font: "Consolas, Cascadia Mono, monospace", brush: secondary, size: 13, lineBreakAfter);
                continue;
            }
            if (inFence)
            {
                AddRun(line, font: "Consolas, Cascadia Mono, monospace", brush: secondary, size: 13, lineBreakAfter);
                continue;
            }

            var hashes = 0;
            while (hashes < line.Length && line[hashes] == '#') hashes++;
            if (hashes is >= 1 and <= 6 && hashes < line.Length && line[hashes] == ' ')
            {
                AddRun(new string('#', hashes) + " ", brush: secondary, size: 13);
                AddInline(line[(hashes + 1)..], secondary, accent, boldSize: HeadingSizes[hashes - 1]);
                if (lineBreakAfter) PreviewParagraph.Inlines.Add(new LineBreak());
                continue;
            }

            AddInline(line, secondary, accent, boldSize: null);
            if (lineBreakAfter) PreviewParagraph.Inlines.Add(new LineBreak());
        }

        if (!string.IsNullOrEmpty(tail))
            AddRun(tail, size: 14);
    }

    private void AddRun(string text, string? font = null, Brush? brush = null, double size = 14, bool lineBreakAfter = false)
    {
        if (text.Length == 0 && !lineBreakAfter) return;
        var run = new Run { Text = text, FontSize = size };
        if (font != null) run.FontFamily = new FontFamily(font);
        if (brush != null) run.Foreground = brush;
        PreviewParagraph.Inlines.Add(run);
        if (lineBreakAfter) PreviewParagraph.Inlines.Add(new LineBreak());
    }

    private void AddInline(string line, Brush secondary, Brush accent, double? boldSize)
    {
        var plain = new System.Text.StringBuilder();
        void Flush()
        {
            if (plain.Length == 0) return;
            PreviewParagraph.Inlines.Add(new Run { Text = plain.ToString(), FontSize = 14 });
            plain.Clear();
        }

        var i = 0;
        while (i < line.Length)
        {
            var c = line[i];

            if (c == '`')
            {
                var end = line.IndexOf('`', i + 1);
                if (end > i + 1)
                {
                    Flush();
                    PreviewParagraph.Inlines.Add(new Run
                    {
                        Text = line[(i + 1)..end],
                        FontFamily = new FontFamily("Consolas, Cascadia Mono, monospace"),
                        FontWeight = Microsoft.UI.Text.FontWeights.SemiBold,
                        FontSize = 14,
                    });
                    i = end + 1;
                    continue;
                }
            }
            else if (c == '*' && i + 1 < line.Length && line[i + 1] == '*')
            {
                var end = line.IndexOf("**", i + 2, StringComparison.Ordinal);
                if (end > i + 2)
                {
                    Flush();
                    PreviewParagraph.Inlines.Add(new Run
                    {
                        Text = line[(i + 2)..end],
                        FontWeight = Microsoft.UI.Text.FontWeights.Bold,
                        FontSize = boldSize ?? 14,
                    });
                    i = end + 2;
                    continue;
                }
            }
            else if (c == '*')
            {
                var end = line.IndexOf('*', i + 1);
                if (end > i + 1)
                {
                    Flush();
                    PreviewParagraph.Inlines.Add(new Run
                    {
                        Text = line[(i + 1)..end],
                        FontStyle = Windows.UI.Text.FontStyle.Italic,
                        FontSize = 14,
                    });
                    i = end + 1;
                    continue;
                }
            }
            else if (c == '[')
            {
                var close = line.IndexOf(']', i + 1);
                if (close > i + 1 && close + 1 < line.Length && line[close + 1] == '(')
                {
                    var urlEnd = line.IndexOf(')', close + 2);
                    if (urlEnd > close + 2)
                    {
                        Flush();
                        PreviewParagraph.Inlines.Add(new Run
                        {
                            Text = line[(i + 1)..close],
                            TextDecorations = Windows.UI.Text.TextDecorations.Underline,
                            Foreground = accent,
                            FontSize = 14,
                        });
                        i = urlEnd + 1;
                        continue;
                    }
                }
            }

            plain.Append(c);
            i++;
        }
        Flush();
    }

    // ---------------------------------------------------------------
    // Progress pill
    // ---------------------------------------------------------------
    private void RefreshPill()
    {
        var jobs = ExpandSelection();
        if (jobs.Count == 0)
        {
            ProgressPill.Visibility = Visibility.Collapsed;
            return;
        }
        var active = jobs.Where(j => j.IsRunning || j.PendingStart || j.IsPaused).ToList();
        if (active.Count == 0)
        {
            ProgressPill.Visibility = Visibility.Collapsed;
            return;
        }
        ProgressPill.Visibility = Visibility.Visible;

        if (jobs.Count == 1)
        {
            var job = jobs[0];
            if (job.IsPaused)
                PillStatus.Text = job.IsCheckpointable ? "Paused" : "Stopped";
            else
            {
                var label = IsStreamingJob(job) ? StreamingLabel(job) : PhaseLabel(job.Phase);
                // Keep the percent while running; never leave the pill
                // without text (no engine placeholder either).
                PillStatus.Text = job.Percent is { } percent ? $"{label} {percent:0}%" : label;
            }
        }
        else
        {
            var converting = jobs.Count(j => j.IsRunning && !j.IsPaused);
            var paused = jobs.Count(j => j.IsPaused);
            var queued = jobs.Count(j => j.PendingStart && !j.IsPaused);
            var done = jobs.Count(j => j.Phase == CoreBridge.MdPhaseDone || j.Percent == 100);
            var parts = new List<string>();
            if (converting > 0) parts.Add($"{converting} converting");
            if (paused > 0) parts.Add($"{paused} paused");
            if (queued > 0) parts.Add($"{queued} queued");
            if (done > 0) parts.Add($"{done}/{jobs.Count} done");
            PillStatus.Text = string.Join(" · ", parts);
        }

        if (active.All(j => j.Percent != null))
        {
            PillProgress.IsIndeterminate = false;
            var terminalCount = jobs.Count(j => !j.IsRunning && !j.PendingStart && !j.IsPaused);
            PillProgress.Value = terminalCount > 0 && jobs.Count > 1
                ? (double)terminalCount / jobs.Count * 100.0
                : active.Average(j => (double)j.Percent!.Value);
        }
        else
        {
            PillProgress.IsIndeterminate = true;
        }
        UpdatePauseButtons();
    }

    // ---------------------------------------------------------------
    // Inspector
    // ---------------------------------------------------------------
    /// <summary>
    /// Main card corners: flush with the window edges. The top-left
    /// rounds only while the jobs pane is open (it is the edge shared
    /// with the sidebar), and the top-right only while the inspector
    /// occupies the right side.
    /// </summary>
    private void UpdateMainCardCorners()
    {
        var corners = new CornerRadius(
            MainSplitView.IsPaneOpen ? 12 : 0,
            InspectorPane.Visibility == Visibility.Visible ? 12 : 0,
            0, 0);
        MainCard.CornerRadius = corners;
        // The status banner is the first row inside the card, so it
        // carries the same corners: the top-right stays square unless
        // the inspector occupies that side, and the top-left follows
        // the pane.
        StatusBar.CornerRadius = corners;
    }

    /// <summary>
    /// Slides the file-info pane in or out. The main card's top-right
    /// corner flips with it (CornerRadius is a struct value, so it
    /// can't be animated - it changes as the slide starts/ends).
    /// </summary>
    private void AnimateInspector(bool show)
    {
        var duration = new Duration(TimeSpan.FromMilliseconds(180));
        var ease = new CubicEase { EasingMode = EasingMode.EaseOut };
        DoubleAnimation Anim(double from, double to, bool dependent = false) => new()
        {
            From = from,
            To = to,
            Duration = duration,
            EasingFunction = ease,
            FillBehavior = FillBehavior.Stop,
            EnableDependentAnimation = dependent,
        };

        var width = Anim(show ? 0 : InspectorWidth, show ? InspectorWidth : 0, dependent: true);
        Storyboard.SetTarget(width, InspectorPane);
        Storyboard.SetTargetProperty(width, "Width");
        var fade = Anim(show ? 0 : 1, show ? 1 : 0);
        Storyboard.SetTarget(fade, InspectorPane);
        Storyboard.SetTargetProperty(fade, "Opacity");

        var storyboard = new Storyboard();
        storyboard.Children.Add(width);
        storyboard.Children.Add(fade);

        // A reopen must cancel a close still sliding out: its Completed
        // handler would otherwise collapse the pane right after showing.
        var previous = _inspectorStoryboard;
        _inspectorStoryboard = null;
        previous?.Stop();

        if (show)
        {
            InspectorPane.Visibility = Visibility.Visible;
            UpdateMainCardCorners();
            // Base values the stopped animation falls back to.
            InspectorPane.Width = InspectorWidth;
            InspectorPane.Opacity = 1;
        }
        else
        {
            InspectorPane.Width = 0;
            InspectorPane.Opacity = 0;
            storyboard.Completed += (_, _) =>
            {
                if (!ReferenceEquals(_inspectorStoryboard, storyboard)) return;
                _inspectorStoryboard = null;
                InspectorPane.Visibility = Visibility.Collapsed;
                UpdateMainCardCorners();
            };
        }
        _inspectorStoryboard = storyboard;
        storyboard.Begin();
    }

    private void InspectorToggle_Click(object sender, RoutedEventArgs e)
    {
        var on = InspectorToggle.IsChecked == true;
        AnimateInspector(on);
        if (!on)
        {
            HideInspPreview();
        }
        else
        {
            RefreshInspector();
        }
    }

    private void RefreshInspector()
    {
        if (InspectorPane.Visibility != Visibility.Visible) return;
        var expanded = ExpandSelection();
        if (_selection.Count == 0)
        {
            InspTitle.Text = "";
            InspKindSize.Text = "";
            InspSummary.Visibility = Visibility.Collapsed;
            InspSingle.Visibility = Visibility.Visible;
            InspKind.Text = InspFormat.Text = InspEngine.Text = "";
            InspEngineRow.Visibility = Visibility.Collapsed;
            InspChars.Text = InspWords.Text = InspSize.Text = "";
            InspLog.Text = "";
            HideInspPreview();
            return;
        }

        if (_selection.Count > 1)
        {
            InspTitle.Text = $"{_selection.Count} items selected";
            InspKindSize.Text = $"{expanded.Count} files";
            InspSingle.Visibility = Visibility.Collapsed;
            InspSummary.Visibility = Visibility.Visible;
            InspSummary.Text =
                $"Files: {expanded.Count}\n" +
                $"Total size: {Job.FormatBytes(expanded.Sum(j => j.SizeBytes))}\n" +
                $"Words: {expanded.Sum(j => j.WordCount)}\n" +
                $"Characters: {expanded.Sum(j => j.Output.Length)}";
            var logs = expanded.SelectMany(j => j.Log).TakeLast(30);
            InspLog.Text = string.Join("\n", logs);
            HideInspPreview();
            return;
        }

        // Exactly one selection here; _selected can only be null if the
        // two were ever out of step, so fall back to the list.
        var job = _selected ?? _selection[0];
        InspSummary.Visibility = Visibility.Collapsed;
        InspSingle.Visibility = Visibility.Visible;
        InspTitle.Text = job.Name;
        if (job.IsFolder)
        {
            var kids = ChildrenOf(job);
            InspKindSize.Text = $"Folder · {kids.Count} files · {Job.FormatBytes(kids.Sum(k => k.SizeBytes))}";
            InspLog.Text = string.Join("\n", kids.SelectMany(k => k.Log).TakeLast(30));
        }
        else
        {
            InspKindSize.Text = $"{job.KindLabel} · {job.SizeString}";
            InspLog.Text = string.Join("\n", job.Log.TakeLast(40));
        }
        InspKind.Text = job.IsFolder ? "Folder" : job.KindLabel;
        InspFormat.Text = job.IsFolder ? "—" : (job.Extension.Length > 0 ? job.Extension.ToUpperInvariant() : "—");
        // Engine only when the core named one: no placeholder row.
        InspEngine.Text = job.EngineUsed ?? "";
        InspEngineRow.Visibility = string.IsNullOrEmpty(job.EngineUsed) ? Visibility.Collapsed : Visibility.Visible;
        InspChars.Text = job.Output.Length.ToString();
        InspWords.Text = job.WordCount.ToString();
        InspSize.Text = job.IsFolder
            ? Job.FormatBytes(ChildrenOf(job).Sum(k => k.SizeBytes))
            : job.SizeString;
        _ = LoadInspectorPreviewAsync(job);
    }

    private void HideInspPreview()
    {
        InspImage.Source = null;
        InspImage.Visibility = Visibility.Collapsed;
        InspMedia.Visibility = Visibility.Collapsed;
        ReleaseInspMedia();
        _inspPreviewKey = null;
        _inspLoadSeq++;
    }

    /// <summary>
    /// Drops the inspector's current media player and source.
    /// MediaPlayerElement does not own them, so each one has to be
    /// disposed before it is replaced or the pane is hidden.
    /// </summary>
    private void ReleaseInspMedia()
    {
        // Detach from the element before disposing: a player/source still
        // attached to MediaPlayerElement stays referenced (and playing).
        try { InspMedia.SetMediaPlayer(null); } catch (Exception) { }
        try { InspMedia.Source = null; } catch (Exception) { }
        var player = _inspPlayer;
        var source = _inspSource;
        _inspPlayer = null;
        _inspSource = null;
        try { player?.Pause(); } catch (Exception) { }
        try { if (player != null) player.Source = null; } catch (Exception) { }
        try { source?.Dispose(); } catch (Exception) { }
        try { player?.Dispose(); } catch (Exception) { }
    }

    private async Task LoadInspectorPreviewAsync(Job job)
    {
        var key = job.Path;
        if (_inspPreviewKey == key) return;
        _inspPreviewKey = key;
        var seq = ++_inspLoadSeq;
        InspImage.Source = null;
        InspImage.Visibility = Visibility.Collapsed;
        InspMedia.Visibility = Visibility.Collapsed;
        ReleaseInspMedia();
        if (job.IsFolder || (job.IsTempSource && !System.IO.File.Exists(job.Path)))
        {
            ClearInspPreviewKey(seq);
            return;
        }
        // Don't preview a file the converter is reading right now: the
        // WinRT decoders fail with E_ACCESSDENIED on the locked file and
        // that async failure escapes any managed try/catch (stowed
        // exception -> process abort). The preview loads once it's done.
        if (job.IsRunning || job.PendingStart)
        {
            ClearInspPreviewKey(seq);
            return;
        }

        try
        {
            var file = await StorageFile.GetFileFromPathAsync(job.Path);
            if (job.IsImage)
            {
                using var stream = await file.OpenReadAsync();
                var bmp = new BitmapImage { DecodePixelWidth = 420 };
                await bmp.SetSourceAsync(stream);
                if (seq != _inspLoadSeq) return;
                InspImage.Source = bmp;
                InspImage.Visibility = Visibility.Visible;
            }
            else if (job.Extension == "pdf")
            {
                var doc = await PdfDocument.LoadFromFileAsync(file);
                if (doc.PageCount == 0)
                {
                    ClearInspPreviewKey(seq);
                    return;
                }
                using var page = doc.GetPage(0);
                using var stream = new InMemoryRandomAccessStream();
                await page.RenderToStreamAsync(stream);
                stream.Seek(0);
                var bmp = new BitmapImage { DecodePixelWidth = 420 };
                await bmp.SetSourceAsync(stream);
                if (seq != _inspLoadSeq) return;
                InspImage.Source = bmp;
                InspImage.Visibility = Visibility.Visible;
            }
            else if (job.IsAudio || job.IsVideo)
            {
                var source = MediaSource.CreateFromStorageFile(file);
                var player = new MediaPlayer { Source = source };
                if (seq != _inspLoadSeq)
                {
                    player.Dispose();
                    source.Dispose();
                    return;
                }
                ReleaseInspMedia();
                _inspPlayer = player;
                _inspSource = source;
                InspMedia.SetMediaPlayer(player);
                InspMedia.AreTransportControlsEnabled = true;
                InspMedia.Visibility = Visibility.Visible;
            }
            else
            {
                var thumb = await file.GetThumbnailAsync(Windows.Storage.FileProperties.ThumbnailMode.SingleItem, 420u);
                if (thumb == null || thumb.Type != Windows.Storage.FileProperties.ThumbnailType.Image)
                {
                    ClearInspPreviewKey(seq);
                    return;
                }
                using var stream = thumb;
                var bmp = new BitmapImage { DecodePixelWidth = 420 };
                await bmp.SetSourceAsync(stream);
                if (seq != _inspLoadSeq) return;
                InspImage.Source = bmp;
                InspImage.Visibility = Visibility.Visible;
            }
        }
        catch (Exception)
        {
            ClearInspPreviewKey(seq);
        }
    }

    private void ClearInspPreviewKey(int seq)
    {
        if (seq == _inspLoadSeq) _inspPreviewKey = null;
    }
}
