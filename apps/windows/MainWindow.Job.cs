using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.CompilerServices;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace Markdownify;

public sealed partial class MainWindow : Window
{
    // ---------------------------------------------------------------
    // Job model
    // ---------------------------------------------------------------
    private sealed class Job : INotifyPropertyChanged
    {
        /// <summary>
        /// A folder import already has the core's classification (and the
        /// file size) from the background scan: pass them so constructing
        /// the Job on the UI thread does no file I/O and no core call.
        /// </summary>
        [System.Diagnostics.CodeAnalysis.SetsRequiredMembers]
        public Job(string path, CoreBridge.FileClass? fileClass = null, long? sizeBytes = null)
        {
            Path = path;
            Name = System.IO.Path.GetFileName(path);
            SizeBytes = sizeBytes ?? TryFileSize(path);
            // One classification per path, computed once by the core.
            Class = fileClass ?? TryClassify(path);
        }

        private static long TryFileSize(string path)
        {
            try { return new System.IO.FileInfo(path).Length; }
            catch (Exception) { return 0; }
        }

        private static CoreBridge.FileClass? TryClassify(string path)
        {
            try { return CoreBridge.Classify(path); }
            catch (Exception) { return null; /* core unavailable: UI-only degradation */ }
        }

        public Guid Id { get; } = Guid.NewGuid();
        public required string Path { get; init; }
        public required string Name { get; init; }
        public string? RelName { get; init; }
        /// <summary>Parent folder job identity (never the path: two imports of the same folder must not share children).</summary>
        public Guid? ParentFolderId { get; init; }
        public bool IsFolder { get; init; }
        public bool IsTempSource { get; init; }
        public ulong? CoreJobId { get; set; }
        public bool CoreAlive { get; set; }
        public bool ResumeClearOnDelta { get; set; }
        /// <summary>Monotonic start mark for Activity-log elapsed suffixes.</summary>
        public System.Diagnostics.Stopwatch? Clock { get; set; }
        public DateTime LastPreviewSync { get; set; } = DateTime.MinValue;
        public List<string> Log { get; } = new();

        public string DisplayName =>
            ParentFolderId != null ? "    " + (RelName ?? Name) : Name;

        public string Extension =>
            System.IO.Path.GetExtension(Path).TrimStart('.').ToLowerInvariant();

        /// <summary>
        /// Core classification of <see cref="Path"/> (null when the core is
        /// unavailable). All type facts below derive from it.
        /// </summary>
        public CoreBridge.FileClass? Class { get; }

        public long SizeBytes { get; }
        public string SizeString => SizeBytes > 0 ? FormatBytes(SizeBytes) : "";

        public static string FormatBytes(long bytes)
        {
            if (bytes < 1024) return $"{bytes} B";
            double v = bytes;
            int i = -1;
            do { v /= 1024; i++; } while (v >= 1024 && i < SizeUnits.Length - 1);
            return $"{v:0.#} {SizeUnits[i]}";
        }

        private static readonly string[] SizeUnits = { "KB", "MB", "GB", "TB" };

        private string _status = "Queued";
        /// <summary>Short state text; the row subtitle derives from it (see <see cref="StatusLine"/>).</summary>
        public string Status
        {
            get => _status;
            set => SetField(ref _status, value);
        }

        /// <summary>
        /// List row subtitle: live/useful text only. Finished rows show
        /// nothing (the preview and inspector carry the result), skipped
        /// and failed rows keep their one-line reason. Folders only carry
        /// live text (scanning/converting, or paused); their file count is
        /// the trailing badge, never a "Done · ..." summary.
        /// </summary>
        public string StatusLine
        {
            get
            {
                if (IsFolder) return Status;
                if (IsSkipped) return "Skipped - unsupported type";
                if (IsError) return Status;
                if (IsPaused) return IsCheckpointable ? "Paused" : "Stopped";
                if (Phase is CoreBridge.MdPhaseDone or CoreBridge.MdPhaseFailed or CoreBridge.MdPhaseCancelled)
                    return "";
                if (PendingStart || Phase == CoreBridge.MdPhaseQueued) return "Queued";
                var label = MainWindow.PhaseLabel(Phase);
                return Percent is { } percent ? $"{label} {percent:0}%" : label;
            }
        }

        /// <summary>
        /// Collapse the subtitle line when there is nothing to say, so a
        /// finished row is one centered line instead of a name on top of
        /// an empty row.
        /// </summary>
        public Microsoft.UI.Xaml.Visibility StatusLineVisibility =>
            string.IsNullOrEmpty(StatusLine)
                ? Microsoft.UI.Xaml.Visibility.Collapsed
                : Microsoft.UI.Xaml.Visibility.Visible;

        /// <summary>
        /// Explicit height for the subtitle line: 0 when there is nothing to
        /// say, Auto (NaN) otherwise. Bound in addition to
        /// <see cref="StatusLineVisibility"/> so an empty subtitle can never
        /// reserve a text line even if the Visibility binding lags or is
        /// ignored: the row stays exactly one centered line.
        /// </summary>
        public double StatusLineHeight =>
            string.IsNullOrEmpty(StatusLine) ? 0 : double.NaN;

        private int _childCount;
        /// <summary>Children a folder row aggregates (0 for ordinary files).</summary>
        public int ChildCount
        {
            get => _childCount;
            set
            {
                if (!SetField(ref _childCount, value)) return;
                PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(nameof(TrailingText)));
                PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(nameof(TrailingVisibility)));
            }
        }

        /// <summary>
        /// Trailing row badge (right edge): percent while a job runs, the
        /// child count for an idle folder, the size for an idle file. A
        /// folder's terminal summary lives nowhere: an idle folder row is
        /// one clean line with "N files" on the right.
        /// </summary>
        public string TrailingText
        {
            get
            {
                if (IsFolder)
                {
                    if (IsRunning)
                        return Percent is { } percent ? $"{percent:0}%" : "";
                    return _childCount == 1 ? "1 file" : $"{_childCount} files";
                }
                return SizeString;
            }
        }

        public Microsoft.UI.Xaml.Visibility TrailingVisibility =>
            string.IsNullOrEmpty(TrailingText)
                ? Microsoft.UI.Xaml.Visibility.Collapsed
                : Microsoft.UI.Xaml.Visibility.Visible;

        private int _phase;
        /// <summary>MdJobPhase of the last delivered batch.</summary>
        public int Phase { get => _phase; set => SetField(ref _phase, value); }

        private string _output = "";
        public string Output { get => _output; set => SetField(ref _output, value); }
        /// <summary>Character count shown in the multi-selection summary row.</summary>
        public string CharacterCountText => $"{Output.Length} characters";

        private int _wordCount;
        public int WordCount { get => _wordCount; set => SetField(ref _wordCount, value); }

        // Streamed output grows one delta at a time; appending to a
        // StringBuilder avoids the O(n^2) copy of `RawOutput += delta`.
        // The string snapshot is refreshed only when materialized (the
        // 250 ms preview cadence and terminal), on the UI thread.
        private readonly System.Text.StringBuilder _rawOutput = new();
        private string _rawOutputText = "";
        private int _materializedLength;
        private bool _rawOutputDirty;

        /// <summary>Latest materialized raw output (see <see cref="MaterializeRawOutput"/>).</summary>
        public string RawOutput => _rawOutputText;

        /// <summary>Last <see cref="Output"/> length accounted by the window's byte cap.</summary>
        public int TrackedOutputLength { get; set; }

        /// <summary>Drops the stream and the materialized text (pruned jobs).</summary>
        public void ReleaseOutput()
        {
            _rawOutput.Clear();
            _rawOutput.Capacity = 0;
            _rawOutputText = "";
            _materializedLength = 0;
            _rawOutputDirty = false;
            Output = "";
        }

        /// <summary>Appends one streamed delta without copying the accumulated output.</summary>
        public void AppendRawOutput(string text)
        {
            if (text.Length == 0) return;
            _rawOutput.Append(text);
            _rawOutputDirty = true;
        }

        /// <summary>Drops the accumulated stream (a resume restarts the output).</summary>
        public void ClearRawOutput()
        {
            _rawOutput.Clear();
            _rawOutputText = "";
            _materializedLength = 0;
            _rawOutputDirty = false;
        }

        /// <summary>Replaces the accumulated stream (terminal snapshot or a note).</summary>
        public void SetRawOutput(string text)
        {
            _rawOutput.Clear();
            _rawOutput.Append(text);
            _rawOutputText = text;
            _materializedLength = text.Length;
            _rawOutputDirty = false;
        }

        /// <summary>
        /// Copies pending deltas into <see cref="RawOutput"/> and returns it.
        /// Only the suffix appended since the last call is copied, so the
        /// 250 ms preview cadence never rebuilds the whole document.
        /// </summary>
        public string MaterializeRawOutput()
        {
            if (_rawOutputDirty)
            {
                if (_rawOutput.Length >= _materializedLength)
                    _rawOutputText += _rawOutput.ToString(
                        _materializedLength, _rawOutput.Length - _materializedLength);
                else
                    _rawOutputText = _rawOutput.ToString(); // cleared/reset under us
                _materializedLength = _rawOutput.Length;
                _rawOutputDirty = false;
            }
            return _rawOutputText;
        }

        private bool _reflowed;
        public bool Reflowed { get => _reflowed; set => SetField(ref _reflowed, value); }

        private float? _percent;
        public float? Percent { get => _percent; set => SetField(ref _percent, value); }

        private bool _isError;
        public bool IsError { get => _isError; set => SetField(ref _isError, value); }

        private bool _isSkipped;
        /// <summary>The file was never queued (unsupported type).</summary>
        public bool IsSkipped { get => _isSkipped; set => SetField(ref _isSkipped, value); }

        private bool _isRunning;
        public bool IsRunning { get => _isRunning; set => SetField(ref _isRunning, value); }

        private bool _isPaused;
        public bool IsPaused { get => _isPaused; set => SetField(ref _isPaused, value); }

        private bool _pendingStart;
        public bool PendingStart { get => _pendingStart; set => SetField(ref _pendingStart, value); }

        private string? _engineUsed;
        public string? EngineUsed { get => _engineUsed; set => SetField(ref _engineUsed, value); }

        private bool _isExpanded = true;
        public bool IsExpanded
        {
            get => _isExpanded;
            set
            {
                if (SetField(ref _isExpanded, value))
                    PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(nameof(ChevronGlyph)));
            }
        }

        /// <summary>Folder chevron glyph (down = expanded).</summary>
        public string ChevronGlyph => _isExpanded ? "\uE70D" : "\uE76C";
        public Visibility ChevronVisibility => IsFolder ? Visibility.Visible : Visibility.Collapsed;
        /// <summary>Indent for rows that belong to a folder.</summary>
        public Thickness RowIndent =>
            ParentFolderId != null ? new Thickness(16, 0, 0, 0) : new Thickness(0);

        public bool IsCheckpointable => Class?.Checkpointable ?? false;

        public bool IsPlainTextSource => Class?.PlainText ?? false;

        public bool IsVideo => Class?.IsVideo ?? false;

        public bool IsAudio => Class?.IsAudio ?? false;

        public bool IsImage => Class?.IsImage ?? false;

        public string KindLabel => Class is { } c
            ? c.Kind switch
            {
                CoreBridge.MdKindText => "Text",
                CoreBridge.MdKindMarkup => "Markup",
                CoreBridge.MdKindData => "Data",
                CoreBridge.MdKindDocument => "Document",
                CoreBridge.MdKindSpreadsheet => "Spreadsheet",
                CoreBridge.MdKindSlides => "Slides",
                CoreBridge.MdKindImage => "Image",
                CoreBridge.MdKindAudio => "Audio",
                CoreBridge.MdKindVideo => "Video",
                CoreBridge.MdKindArchive => "Archive",
                CoreBridge.MdKindDatabase => "Database",
                CoreBridge.MdKindFolder => "Folder",
                _ => "Other",
            }
            : "Other";

        /// <summary>
        /// UI-only mapping from the core classification to a Segoe Fluent
        /// Icons glyph: media flags first, then the non-media kinds. The
        /// Symbol enum has no database glyph, so the row template renders
        /// this string with a FontIcon instead of a SymbolIcon.
        /// </summary>
        public string IconGlyph
        {
            get
            {
                if (IsFolder) return "\uE8B7"; // Folder
                if (Class is not { } c) return "\uE8A5"; // Document
                if (c.IsImage) return "\uE8B9"; // Pictures
                if (c.IsAudio) return "\uE90B"; // MusicInfo
                if (c.IsVideo) return "\uE714"; // Video
                return c.Kind switch
                {
                    CoreBridge.MdKindMarkup => "\uE774", // Globe
                    CoreBridge.MdKindSlides => "\uE786", // SlideShow
                    CoreBridge.MdKindArchive => "\uE7B8", // Package
                    CoreBridge.MdKindFolder => "\uE8B7", // Folder
                    // No database glyph exists in Segoe MDL2 Assets/Fluent Icons.
                    CoreBridge.MdKindDatabase => "\uEDA2", // HardDrive
                    CoreBridge.MdKindData => "\uE943", // Code
                    CoreBridge.MdKindSpreadsheet => "\uF0E2", // GridView
                    CoreBridge.MdKindText => "\uE8D2", // Font
                    CoreBridge.MdKindDocument when Extension == "pdf" => "\uEA90", // PDF
                    _ => "\uE8A5", // Document
                };
            }
        }

        public event PropertyChangedEventHandler? PropertyChanged;

        private bool SetField<T>(ref T field, T value, [CallerMemberName] string? name = null)
        {
            if (EqualityComparer<T>.Default.Equals(field, value)) return false;
            field = value;
            PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(name));
            // The row subtitle is derived from several fields: refresh it
            // whenever one of them changes (the template binds only to it).
            if (name is nameof(Status) or nameof(Phase) or nameof(Percent)
                or nameof(IsError) or nameof(IsSkipped) or nameof(IsRunning)
                or nameof(IsPaused) or nameof(PendingStart))
            {
                PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(nameof(StatusLine)));
                PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(nameof(StatusLineVisibility)));
                PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(nameof(StatusLineHeight)));
            }
            // The trailing badge is percent-driven while running (folders)
            // and count-driven when idle (Folder.ChildCount notifies too).
            if (name is nameof(IsRunning) or nameof(Percent))
            {
                PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(nameof(TrailingText)));
                PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(nameof(TrailingVisibility)));
            }
            if (name is nameof(Output))
                PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(nameof(CharacterCountText)));
            return true;
        }
    }
}
