using System.Runtime.InteropServices;
using System.Text;
using System.Runtime.CompilerServices;

namespace Markdownify;

/// <summary>
/// P/Invoke bridge to markdownify_core (typed C ABI v1 - see
/// core/include/markdownify.h). The Rust core owns conversion + job
/// streaming; this frontend only picks files, receives events (push sink),
/// and renders. Event payloads are Markdown-only: embedded assets never
/// cross to frontends (the core streams asset text into the Markdown).
///
/// Strings are <see cref="MdStr"/> (pointer + length, UTF-8, NOT
/// NUL-terminated). Inputs are borrowed for the duration of the call;
/// owned outputs are released with md_str_free.
/// </summary>
internal static partial class CoreBridge
{
    private const string Dll = "markdownify_core";

    // ---- Frozen ABI constants (core/include/markdownify.h) ----
    public const uint AbiVersion = 1;

    public const int MdEventProgress = 0;
    public const int MdEventOutputDelta = 1;
    public const int MdEventCompleted = 2;
    public const int MdEventFailed = 3;
    public const int MdEventCancelled = 4;

    public const int MdStateQueued = 0;
    public const int MdStateRunning = 1;
    public const int MdStateSucceeded = 2;
    public const int MdStateFailed = 3;
    public const int MdStateCancelled = 4;

    public const int MdPhaseQueued = 0;
    public const int MdPhaseRunning = 1;
    public const int MdPhaseOcr = 2;
    public const int MdPhaseSpeech = 3;
    public const int MdPhaseCaptions = 4;
    public const int MdPhaseReflow = 5;
    public const int MdPhaseDone = 6;
    public const int MdPhaseFailed = 7;
    public const int MdPhaseCancelled = 8;

    public const int MdEngineNone = 0;
    public const int MdEngineOcr = 1;
    public const int MdEngineSpeech = 2;
    public const int MdEngineCaptions = 3;
    public const int MdEngineRichText = 4;
    public const int MdEngineContacts = 5;
    public const int MdEngineText = 6;
    public const int MdEnginePdfText = 7;
    public const int MdEnginePdfRender = 8;
    public const int MdEngineOther = 9;

    public const int MdKindText = 0;
    public const int MdKindMarkup = 1;
    public const int MdKindData = 2;
    public const int MdKindDocument = 3;
    public const int MdKindSpreadsheet = 4;
    public const int MdKindSlides = 5;
    public const int MdKindImage = 6;
    public const int MdKindAudio = 7;
    public const int MdKindVideo = 8;
    public const int MdKindArchive = 9;
    public const int MdKindDatabase = 10;
    public const int MdKindFolder = 11;
    public const int MdKindOther = 12;

    public const int MdCategoryDocument = 0;
    public const int MdCategoryImage = 1;
    public const int MdCategoryAudio = 2;
    public const int MdCategoryArchive = 3;
    public const int MdCategoryText = 4;
    public const int MdCategoryData = 5;

    // ---------------------------------------------------------------
    // Struct mirrors (LayoutKind.Sequential, no packing)
    // ---------------------------------------------------------------

    /// <summary>Borrowed UTF-8 slice; empty is {NULL, 0}.</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal unsafe struct MdStr
    {
        public byte* Ptr;
        public nuint Len;
    }

    /// <summary>One event (`type` is an MdEventType).</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal unsafe struct MdEvent
    {
        public uint StructSize;
        public int Type;
        public int HasPercent;
        public float Percent;
        public MdStr Message;
        public MdStr Text;
        public MdStr Output;
        public MdStr Error;
        public int Loggable;
        public int Phase;
        public uint DurationMs;
    }

    /// <summary>One coalesced delivery unit (`state` is an MdState).</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal unsafe struct MdBatch
    {
        public uint StructSize;
        public uint AbiVersion;
        public ulong JobId;
        public int State;
        public uint EventCount;
        public MdEvent* Events;
        public MdStr Output;
        public int Phase;
        public int EngineKind;
        public MdStr EngineLabel;
        public MdStr StatusDetail;
        public uint WordCount;
        public int IsTerminal;
    }

    /// <summary>ABI probe filled by md_layout().</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal struct MdLayout
    {
        public uint StructSize;
        public uint AbiVersion;
        public uint StrSize;
        public uint StrAlign;
        public uint EventSize;
        public uint EventAlign;
        public uint BatchSize;
        public uint BatchAlign;
        public uint FolderReportSize;
        public uint FolderReportAlign;
    }

    /// <summary>Classification of one path (md_classify).</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal struct MdFileClass
    {
        public uint StructSize;
        public int Supported;
        public int Category;
        public int Kind;
        public int Checkpointable;
        public int PlainText;
        public int IsImage;
        public int IsVideo;
        public int IsAudio;
        public int IsFolder;
    }

    /// <summary>Platform/engine facts for the settings UI (md_capabilities).</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal struct MdCapabilities
    {
        public uint StructSize;
        public uint AbiVersion;
        public int HasOcr;
        public int HasSpeech;
        public int HasPdfRenderer;
        public int HasMediaMetadata;
        public int HasAiReflow;
    }

    // ---------------------------------------------------------------
    // Managed value types handed to the UI thread
    // ---------------------------------------------------------------

    /// <summary>
    /// One event copied out of the borrowed native batch. Strings are null
    /// when the corresponding MdStr was empty.
    /// </summary>
    internal readonly record struct CoreEvent(
        int Type,
        bool HasPercent,
        float Percent,
        string? Message,
        string? Text,
        string? Output,
        string? Error,
        bool Loggable,
        int Phase,
        uint DurationMs);

    /// <summary>
    /// One batch copied out of the borrowed native batch. Output is null
    /// when the terminal snapshot is empty; the remaining fields are the
    /// core's job view (phase, engine, status detail, word count).
    /// </summary>
    internal readonly record struct CoreBatch(
        ulong JobId,
        uint AbiVersion,
        int State,
        CoreEvent[] Events,
        string? Output,
        int Phase,
        int EngineKind,
        string? EngineLabel,
        string? StatusDetail,
        uint WordCount,
        bool IsTerminal);

    /// <summary>
    /// Managed copy of MdFileClass. Kind/Category use the frozen
    /// <c>MdKind*</c>/<c>MdCategory*</c> tags.
    /// </summary>
    internal readonly record struct FileClass(
        bool Supported,
        int Category,
        int Kind,
        bool Checkpointable,
        bool PlainText,
        bool IsImage,
        bool IsVideo,
        bool IsAudio,
        bool IsFolder);

    /// <summary>Managed copy of MdCapabilities (engine availability snapshot).</summary>
    internal readonly record struct CoreCapabilities(
        bool HasOcr,
        bool HasSpeech,
        bool HasPdfRenderer,
        bool HasMediaMetadata,
        bool HasAiReflow);

    // ---------------------------------------------------------------
    // Native entry points
    // ---------------------------------------------------------------

    [LibraryImport(Dll, EntryPoint = "md_abi_version")]
    private static partial uint MdAbiVersionRaw();

    [LibraryImport(Dll, EntryPoint = "md_version")]
    private static partial MdStr MdVersionRaw();

    [LibraryImport(Dll, EntryPoint = "md_str_free")]
    private static partial void MdStrFreeRaw(MdStr s);

    [LibraryImport(Dll, EntryPoint = "md_layout")]
    private static unsafe partial int MdLayoutRaw(MdLayout* layout);

    [LibraryImport(Dll, EntryPoint = "md_start_conversion")]
    private static partial ulong MdStartConversionRaw(MdStr path);

    [LibraryImport(Dll, EntryPoint = "md_cancel_conversion")]
    private static partial int MdCancelConversionRaw(ulong jobId);

    [LibraryImport(Dll, EntryPoint = "md_pause_conversion")]
    private static partial int MdPauseConversionRaw(ulong jobId);

    [LibraryImport(Dll, EntryPoint = "md_resume_conversion")]
    private static partial int MdResumeConversionRaw(ulong jobId);

    [LibraryImport(Dll, EntryPoint = "md_forget_conversion")]
    private static partial int MdForgetConversionRaw(ulong jobId);

    [LibraryImport(Dll, EntryPoint = "md_set_event_callback")]
    private static partial int MdSetEventCallbackRaw(IntPtr callback, IntPtr ctx);

    [LibraryImport(Dll, EntryPoint = "md_clear_event_callback")]
    private static partial int MdClearEventCallbackRaw();

    [LibraryImport(Dll, EntryPoint = "md_set_speech_engine")]
    private static partial int MdSetSpeechEngineRaw(MdStr mode);

    [LibraryImport(Dll, EntryPoint = "md_set_ocr_engine")]
    private static partial int MdSetOcrEngineRaw(MdStr mode);

    [LibraryImport(Dll, EntryPoint = "md_set_parser_engine")]
    private static partial int MdSetParserEngineRaw(MdStr kind, MdStr mode);

    [LibraryImport(Dll, EntryPoint = "md_set_category_enabled")]
    private static partial int MdSetCategoryEnabledRaw(MdStr category, int enabled);

    [LibraryImport(Dll, EntryPoint = "md_set_format_enrichment")]
    private static partial int MdSetFormatEnrichmentRaw(MdStr format, int enabled);

    [LibraryImport(Dll, EntryPoint = "md_is_supported")]
    private static partial int MdIsSupportedRaw(MdStr path);

    [LibraryImport(Dll, EntryPoint = "md_classify")]
    private static unsafe partial int MdClassifyRaw(MdStr path, MdFileClass* fileClass);

    [LibraryImport(Dll, EntryPoint = "md_scan_folder")]
    private static partial int MdScanFolderRaw(MdStr path, IntPtr visit, IntPtr ctx);

    [LibraryImport(Dll, EntryPoint = "md_capabilities")]
    private static unsafe partial int MdCapabilitiesRaw(MdCapabilities* capabilities);

    [LibraryImport(Dll, EntryPoint = "md_reflow")]
    private static unsafe partial int MdReflowRaw(MdStr text, MdStr* output);

    // ---------------------------------------------------------------
    // MdStr helpers
    // ---------------------------------------------------------------

    /// <summary>
    /// Runs <paramref name="call"/> with <paramref name="value"/> pinned as
    /// UTF-8 bytes. The bytes stay alive (and NUL bytes are just data) for
    /// the whole call; <see cref="MdStr"/> is never treated as a C string.
    /// Empty/null maps to the ABI empty string {NULL, 0}.
    /// </summary>
    private static unsafe T WithMdStr<T>(string? value, Func<MdStr, T> call)
    {
        if (string.IsNullOrEmpty(value)) return call(default);
        var bytes = Encoding.UTF8.GetBytes(value);
        fixed (byte* ptr = bytes)
        {
            return call(new MdStr { Ptr = ptr, Len = (nuint)bytes.Length });
        }
    }

    // A single field the UI can hold: beyond this the terminal snapshot is
    // truncated rather than exhausting the managed heap.
    private const int MaxCopiedStringChars = 256 * 1024 * 1024;

    /// <summary>Copies a borrowed MdStr to a managed string (null if empty).</summary>
    internal static unsafe string? CopyUtf8(MdStr s)
    {
        if (s.Ptr == null || s.Len == 0) return null;
        if (s.Len <= (nuint)int.MaxValue) return Encoding.UTF8.GetString(s.Ptr, (int)s.Len);

        // A managed string holds at most int.MaxValue UTF-16 units, so a
        // >2 GB field cannot be copied whole; casting to int would throw
        // and drop the entire batch. Decode in chunks instead and keep what
        // fits (the core also streams the text as deltas).
        var decoder = Encoding.UTF8.GetDecoder();
        var chars = new char[64 * 1024];
        var sb = new StringBuilder();
        long offset = 0;
        while (offset < (long)s.Len && sb.Length < MaxCopiedStringChars)
        {
            var chunk = (int)Math.Min(64 * 1024, (long)s.Len - offset);
            int charCount;
            fixed (char* dst = chars)
                charCount = decoder.GetChars(s.Ptr + offset, chunk, dst, chars.Length, flush: false);
            sb.Append(chars, 0, charCount);
            offset += chunk;
        }
        fixed (char* dst = chars)
        {
            var charCount = decoder.GetChars(s.Ptr + offset, 0, dst, chars.Length, flush: true);
            sb.Append(chars, 0, charCount);
        }
        return sb.ToString();
    }

    /// <summary>Copies an owned MdStr and releases it with md_str_free.</summary>
    private static unsafe string TakeString(MdStr s)
    {
        try
        {
            return CopyUtf8(s) ?? "";
        }
        finally
        {
            MdStrFreeRaw(s);
        }
    }

    // ---------------------------------------------------------------
    // Typed wrappers
    // ---------------------------------------------------------------

    public static uint AbiVersionNumber() => MdAbiVersionRaw();

    public static string Version() => TakeString(MdVersionRaw());

    /// <summary>
    /// Register the process-wide push sink. <paramref name="callback"/>
    /// must be an [UnmanagedCallersOnly] function pointer: the core calls it
    /// on its own dispatcher thread (see core/src/ffi.rs), so it must not
    /// block, re-enter any md_* function, or touch XAML/WinRT directly.
    /// <paramref name="ctx"/> is passed through untouched.
    /// </summary>
    public static unsafe bool SetEventCallback(
        delegate* unmanaged[Cdecl]<IntPtr, MdBatch*, void> callback, IntPtr ctx) =>
        // fnptr -> void* -> IntPtr: the raw ABI parameter is just the
        // pointer-sized function address.
        MdSetEventCallbackRaw((IntPtr)(void*)callback, ctx) == 0;

    /// <summary>
    /// Remove the push sink. Blocks until the dispatcher stopped and no
    /// callback is in flight; never call it from the callback itself.
    /// </summary>
    public static int ClearEventCallback() => MdClearEventCallbackRaw();

    public static ulong? StartConversion(string path)
    {
        var jobId = WithMdStr(path, MdStartConversionRaw);
        return jobId == 0 ? null : jobId;
    }

    public static int Cancel(ulong jobId) => MdCancelConversionRaw(jobId);
    public static int Pause(ulong jobId) => MdPauseConversionRaw(jobId);
    public static int Resume(ulong jobId) => MdResumeConversionRaw(jobId);
    public static int Forget(ulong jobId) => MdForgetConversionRaw(jobId);

    public static bool IsSupported(string path) => WithMdStr(path, MdIsSupportedRaw) != 0;

    /// <summary>
    /// Classifies a path (kind/category plus the preview and pause flags).
    /// Returns null when the core rejects the path (an empty path, or a
    /// non-OK status); a missing library still throws, as with every other
    /// wrapper, so callers that must keep the UI alive catch it.
    /// </summary>
    public static unsafe FileClass? Classify(string path)
    {
        if (string.IsNullOrEmpty(path)) return null;
        var bytes = Encoding.UTF8.GetBytes(path);
        fixed (byte* ptr = bytes)
        {
            var mdPath = new MdStr { Ptr = ptr, Len = (nuint)bytes.Length };
            var native = default(MdFileClass);
            native.StructSize = (uint)sizeof(MdFileClass);
            if (MdClassifyRaw(mdPath, &native) != 0) return null;
            return CopyFileClass(&native);
        }
    }

    /// <summary>
    /// Walks a folder with the core (iterative, symlink-cycle safe, hidden
    /// entries skipped - the same walk folder conversion uses) and reports
    /// every file through <paramref name="visit"/>: the path relative to
    /// <paramref name="path"/> (forward slashes) and its classification.
    /// The visitor runs synchronously on the calling thread; there is no
    /// cancellation token, so the walk cannot be cancelled mid-way (it
    /// returns when the core returns). Returns false when the core rejects
    /// the folder; a missing library throws like every other wrapper.
    /// </summary>
    public static unsafe bool ScanFolder(string path, Action<string, FileClass> visit)
    {
        if (string.IsNullOrEmpty(path)) return false;
        var handle = GCHandle.Alloc(visit);
        try
        {
            // fnptr -> void* -> IntPtr, like SetEventCallback: the raw ABI
            // parameter is just the pointer-sized function address.
            return WithMdStr(path, mdPath =>
                MdScanFolderRaw(
                    mdPath,
                    (IntPtr)(void*)(delegate* unmanaged[Cdecl]<IntPtr, MdStr, MdFileClass*, void>)&VisitFile,
                    GCHandle.ToIntPtr(handle)) == 0);
        }
        finally
        {
            handle.Free();
        }
    }

    /// <summary>
    /// Native visitor trampoline. Runs on the thread that called
    /// md_scan_folder (a background thread during folder import): it only
    /// copies the borrowed path/class to managed values and calls the
    /// managed visitor. Never lets an exception unwind into the core.
    /// </summary>
    [UnmanagedCallersOnly(CallConvs = new[] { typeof(CallConvCdecl) })]
    private static unsafe void VisitFile(IntPtr ctx, MdStr relativePath, MdFileClass* fileClass)
    {
        try
        {
            if (ctx == IntPtr.Zero || fileClass == null) return;
            if (GCHandle.FromIntPtr(ctx).Target is not Action<string, FileClass> visit) return;
            if (CopyUtf8(relativePath) is not { } relative) return;
            visit(relative.Replace('\\', '/'), CopyFileClass(fileClass));
        }
        catch (Exception)
        {
            // Never unwind across the C ABI.
        }
    }

    /// <summary>
    /// Copies a native MdFileClass, reading only the fields the producer
    /// actually wrote (struct_size is append-only).
    /// </summary>
    private static unsafe FileClass CopyFileClass(MdFileClass* native)
    {
        var size = native->StructSize;
        return new FileClass(
            size >= 8 && native->Supported != 0,
            size >= 12 ? native->Category : MdCategoryDocument,
            size >= 16 ? native->Kind : MdKindOther,
            size >= 20 && native->Checkpointable != 0,
            size >= 24 && native->PlainText != 0,
            size >= 28 && native->IsImage != 0,
            size >= 32 && native->IsVideo != 0,
            size >= 36 && native->IsAudio != 0,
            size >= 40 && native->IsFolder != 0);
    }

    /// <summary>
    /// Snapshot of the platform/engine capabilities used by the settings
    /// UI. Returns null when the core reports a failure; a missing library
    /// throws like every other wrapper.
    /// </summary>
    public static unsafe CoreCapabilities? Capabilities()
    {
        var native = default(MdCapabilities);
        native.StructSize = (uint)sizeof(MdCapabilities);
        if (MdCapabilitiesRaw(&native) != 0) return null;
        return new CoreCapabilities(
            native.HasOcr != 0,
            native.HasSpeech != 0,
            native.HasPdfRenderer != 0,
            native.HasMediaMetadata != 0,
            native.HasAiReflow != 0);
    }

    public static int SetSpeechEngine(string mode) => WithMdStr(mode, MdSetSpeechEngineRaw);
    public static int SetOcrEngine(string mode) => WithMdStr(mode, MdSetOcrEngineRaw);

    public static int SetParserEngine(string kind, string mode) =>
        WithMdStr(kind, k => WithMdStr(mode, m => MdSetParserEngineRaw(k, m)));

    public static int SetCategoryEnabled(string category, bool enabled) =>
        WithMdStr(category, c => MdSetCategoryEnabledRaw(c, enabled ? 1 : 0));

    public static int SetFormatEnrichment(string format, bool enabled) =>
        WithMdStr(format, f => MdSetFormatEnrichmentRaw(f, enabled ? 1 : 0));

    /// <summary>Reflow Markdown; returns the input unchanged on failure.</summary>
    public static unsafe string Reflow(string markdown)
    {
        var bytes = Encoding.UTF8.GetBytes(markdown ?? "");
        fixed (byte* ptr = bytes)
        {
            var mdText = new MdStr { Ptr = ptr, Len = (nuint)bytes.Length };
            MdStr output = default;
            var status = MdReflowRaw(mdText, &output);
            if (status != 0)
            {
                MdStrFreeRaw(output);
                return markdown ?? "";
            }
            return TakeString(output);
        }
    }

    // ---------------------------------------------------------------
    // Event batch copy (native callback thread -> managed value type)
    // ---------------------------------------------------------------

    /// <summary>
    /// Copies a borrowed native batch into plain managed values. Every
    /// string is copied because the native memory is only valid for the
    /// duration of the callback. Fields are guarded by struct_size so a
    /// newer/older producer cannot make us read past what it wrote.
    /// </summary>
    internal static unsafe CoreBatch CopyBatch(MdBatch* batch)
    {
        var size = batch->StructSize;
        var abiVersion = size >= 8 ? batch->AbiVersion : AbiVersion;
        var jobId = size >= 16 ? batch->JobId : 0;
        var state = size >= 20 ? batch->State : MdStateQueued;
        var eventCount = size >= 24 ? batch->EventCount : 0;
        var eventsPtr = size >= 32 ? batch->Events : null;
        var output = size >= 48 ? CopyUtf8(batch->Output) : null;
        var phase = size >= 52 ? batch->Phase : MdPhaseQueued;
        var engineKind = size >= 56 ? batch->EngineKind : MdEngineNone;
        var engineLabel = size >= 72 ? CopyUtf8(batch->EngineLabel) : null;
        var statusDetail = size >= 88 ? CopyUtf8(batch->StatusDetail) : null;
        var wordCount = size >= 92 ? batch->WordCount : 0u;
        // A short producer may omit is_terminal: fall back to the state.
        var isTerminal = size >= 96
            ? batch->IsTerminal != 0
            : state is MdStateSucceeded or MdStateFailed or MdStateCancelled;

        CoreEvent[] events;
        if (eventCount == 0 || eventsPtr == null)
        {
            events = Array.Empty<CoreEvent>();
        }
        else
        {
            var count = checked((int)eventCount);
            events = new CoreEvent[count];
            for (var i = 0; i < count; i++) events[i] = CopyEvent(eventsPtr + i);
        }
        return new CoreBatch(jobId, abiVersion, state, events, output,
            phase, engineKind, engineLabel, statusDetail, wordCount, isTerminal);
    }

    private static unsafe CoreEvent CopyEvent(MdEvent* e)
    {
        var size = e->StructSize;
        var type = size >= 8 ? e->Type : MdEventProgress;
        var hasPercent = size >= 12 && e->HasPercent != 0;
        var percent = size >= 16 ? e->Percent : 0f;
        var message = size >= 32 ? CopyUtf8(e->Message) : null;
        var text = size >= 48 ? CopyUtf8(e->Text) : null;
        var output = size >= 64 ? CopyUtf8(e->Output) : null;
        var error = size >= 80 ? CopyUtf8(e->Error) : null;
        var loggable = size >= 84 && e->Loggable != 0;
        var phase = size >= 88 ? e->Phase : MdPhaseQueued;
        var durationMs = size >= 92 ? e->DurationMs : 0u;
        return new CoreEvent(type, hasPercent, percent, message, text, output, error,
            loggable, phase, durationMs);
    }

    // ---------------------------------------------------------------
    // Layout assertion (startup)
    // ---------------------------------------------------------------

    /// <summary>
    /// Probes the core with md_layout() and compares the reported sizes and
    /// offsets against the managed mirrors. Logs a clear error on mismatch
    /// (never throws): a wrong mirror would silently corrupt every event.
    /// </summary>
    public static unsafe void VerifyLayout()
    {
        try
        {
            var layout = default(MdLayout);
            layout.StructSize = (uint)sizeof(MdLayout);
            var status = MdLayoutRaw(&layout);
            if (status != 0)
            {
                App.StartupLog($"Core ABI layout probe failed: md_layout returned {status}");
                return;
            }

            if (layout.AbiVersion != AbiVersion)
                App.StartupLog(
                    $"Core ABI version mismatch: core reports {layout.AbiVersion}, app expects {AbiVersion}");

            CheckSize("MdStr", Marshal.SizeOf<MdStr>(), layout.StrSize, layout.StrAlign);
            CheckSize("MdEvent", Marshal.SizeOf<MdEvent>(), layout.EventSize, layout.EventAlign);
            CheckSize("MdBatch", Marshal.SizeOf<MdBatch>(), layout.BatchSize, layout.BatchAlign);

            CheckAlign("MdStr", (uint)sizeof(void*), layout.StrAlign);
            CheckAlign("MdEvent", (uint)sizeof(void*), layout.EventAlign);
            CheckAlign("MdBatch", (uint)sizeof(ulong), layout.BatchAlign);

            CheckOffset<MdStr>("MdStr.Len", nameof(MdStr.Len), (ulong)sizeof(byte*));
            CheckOffset<MdEvent>("MdEvent.Message", nameof(MdEvent.Message), 16);
            CheckOffset<MdEvent>("MdEvent.Text", nameof(MdEvent.Text), 32);
            CheckOffset<MdEvent>("MdEvent.Output", nameof(MdEvent.Output), 48);
            CheckOffset<MdEvent>("MdEvent.Error", nameof(MdEvent.Error), 64);
            CheckOffset<MdBatch>("MdBatch.JobId", nameof(MdBatch.JobId), 8);
            CheckOffset<MdBatch>("MdBatch.State", nameof(MdBatch.State), 16);
            CheckOffset<MdBatch>("MdBatch.EventCount", nameof(MdBatch.EventCount), 20);
            CheckOffset<MdBatch>("MdBatch.Events", nameof(MdBatch.Events), 24);
            CheckOffset<MdBatch>("MdBatch.Output", nameof(MdBatch.Output), 32);

            // The appended view fields: only probe offsets the producer
            // actually wrote (struct_size is append-only).
            if (layout.EventSize >= 84)
                CheckOffset<MdEvent>("MdEvent.Loggable", nameof(MdEvent.Loggable), 80);
            if (layout.EventSize >= 88)
                CheckOffset<MdEvent>("MdEvent.Phase", nameof(MdEvent.Phase), 84);
            if (layout.EventSize >= 92)
                CheckOffset<MdEvent>("MdEvent.DurationMs", nameof(MdEvent.DurationMs), 88);
            if (layout.BatchSize >= 52)
                CheckOffset<MdBatch>("MdBatch.Phase", nameof(MdBatch.Phase), 48);
            if (layout.BatchSize >= 56)
                CheckOffset<MdBatch>("MdBatch.EngineKind", nameof(MdBatch.EngineKind), 52);
            if (layout.BatchSize >= 72)
                CheckOffset<MdBatch>("MdBatch.EngineLabel", nameof(MdBatch.EngineLabel), 56);
            if (layout.BatchSize >= 88)
                CheckOffset<MdBatch>("MdBatch.StatusDetail", nameof(MdBatch.StatusDetail), 72);
            if (layout.BatchSize >= 92)
                CheckOffset<MdBatch>("MdBatch.WordCount", nameof(MdBatch.WordCount), 88);
            if (layout.BatchSize >= 96)
                CheckOffset<MdBatch>("MdBatch.IsTerminal", nameof(MdBatch.IsTerminal), 92);

            // The core has no layout probe for the classification structs;
            // these sizes/offsets are the header's static asserts.
            CheckSize("MdFileClass", Marshal.SizeOf<MdFileClass>(), 40, 4);
            CheckSize("MdCapabilities", Marshal.SizeOf<MdCapabilities>(), 28, 4);
            CheckOffset<MdFileClass>("MdFileClass.Kind", nameof(MdFileClass.Kind), 12);
            CheckOffset<MdFileClass>("MdFileClass.IsFolder", nameof(MdFileClass.IsFolder), 36);
            CheckOffset<MdCapabilities>(
                "MdCapabilities.HasPdfRenderer", nameof(MdCapabilities.HasPdfRenderer), 16);
            CheckOffset<MdCapabilities>(
                "MdCapabilities.HasAiReflow", nameof(MdCapabilities.HasAiReflow), 24);
        }
        catch (Exception ex)
        {
            App.StartupLog($"Core ABI layout check failed: {ex}");
        }
    }

    private static void CheckSize(string name, int managed, uint native, uint align)
    {
        if ((uint)managed != native)
            App.StartupLog(
                $"Core ABI layout mismatch for {name}: managed size {managed}, core size {native} (align {align})");
    }

    private static void CheckAlign(string name, uint expected, uint actual)
    {
        if (actual != expected)
            App.StartupLog(
                $"Core ABI layout mismatch for {name}: core align {actual}, expected {expected}");
    }

    private static void CheckOffset<T>(string label, string field, ulong expected) where T : struct
    {
        var actual = (ulong)Marshal.OffsetOf<T>(field).ToInt64();
        if (actual != expected)
            App.StartupLog(
                $"Core ABI layout mismatch for {label}: managed offset {actual}, expected {expected}");
    }
}
