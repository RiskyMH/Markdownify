package com.riskymh.markdownify

import android.util.Log
import com.sun.jna.Callback
import com.sun.jna.IntegerType
import com.sun.jna.Library
import com.sun.jna.Memory
import com.sun.jna.Native
import com.sun.jna.Pointer
import com.sun.jna.Structure
import com.sun.jna.Structure.FieldOrder

/**
 * JNA bridge to markdownify_core (typed C ABI v1, core/include/markdownify.h).
 *
 * The core ABI carries no JSON: strings cross as [MdStr] (borrowed UTF-8
 * pointer + length, NOT NUL-terminated) and job events arrive as typed
 * [MdBatch] structures through a single push callback.
 *
 * Ownership:
 * - Input strings are borrowed for the duration of the call: [MdStr.of]
 *   allocates the backing [Memory] and parks it in a keep-alive list that
 *   the caller holds until the function returns.
 * - Output strings (md_version, MdStr* out params, MdFolderReport) are
 *   owned by the caller and released exactly once with md_str_free.
 * - MdStr values inside MdBatch/MdEvent are borrowed for the callback
 *   only; [readBatch] copies them into Kotlin Strings immediately.
 * - Host engine callbacks write host-allocated (ptr, len) pairs into
 *   out params: allocate with malloc (never a JVM-managed
 *   buffer) and the core frees them exactly once via [HostFreeCallback].
 */
interface CoreLib : Library {
    fun md_abi_version(): Int
    fun md_version(): MdStr
    fun md_str_free(s: MdStr)
    fun md_layout(out: MdLayout): Int

    // Jobs (0 = invalid input, otherwise the job id).
    fun md_start_conversion(path: MdStr): Long
    fun md_start_folder_conversion(input: MdStr, output: MdStr): Long
    fun md_cancel_conversion(jobId: Long): Int
    fun md_pause_conversion(jobId: Long): Int
    fun md_resume_conversion(jobId: Long): Int
    fun md_forget_conversion(jobId: Long): Int

    // Event delivery.
    fun md_set_event_callback(cb: EventCallback?, ctx: Pointer?): Int
    fun md_clear_event_callback(): Int

    // Settings.
    fun md_set_speech_engine(mode: MdStr): Int
    fun md_set_ocr_engine(mode: MdStr): Int
    fun md_set_parser_engine(kind: MdStr, mode: MdStr): Int
    fun md_set_category_enabled(category: MdStr, enabled: Int): Int
    fun md_set_format_enrichment(format: MdStr, enabled: Int): Int
    fun md_is_supported(path: MdStr): Int

    // Classification / capabilities.
    fun md_classify(path: MdStr, out: MdFileClass): Int
    fun md_capabilities(out: MdCapabilities): Int

    // Synchronous conversions. out/err are MdStr*: a Pointer to writable
    // memory of MdStr().size() bytes, read back with [MdStr] and freed.
    fun md_convert_sync(path: MdStr, out: Pointer, err: Pointer): Int
    fun md_convert_bytes(name: MdStr, data: Pointer, len: SizeT, out: Pointer, err: Pointer): Int
    fun md_reflow(text: MdStr, out: Pointer): Int
    fun md_convert_folder_sync(input: MdStr, output: MdStr, report: MdFolderReport): Int

    // Host engines (typed callbacks): results are host-allocated (ptr, len)
    // pairs written into out params and freed by the core via the
    // registered host free callback.
    fun md_register_ocr(cb: OcrCallback?, freeFn: HostFreeCallback?, ctx: Pointer?): Int
    fun md_unregister_ocr(): Int
    fun md_register_transcriber(cb: TranscriberCallback?, freeFn: HostFreeCallback?, ctx: Pointer?): Int
    fun md_unregister_transcriber(): Int
    fun md_register_pdf_renderer(cb: PdfRenderCallback?, freeFn: HostFreeCallback?, ctx: Pointer?): Int
    fun md_unregister_pdf_renderer(): Int
    fun md_register_media_metadata(cb: MediaMetadataCallback?, freeFn: HostFreeCallback?, ctx: Pointer?): Int
    fun md_unregister_media_metadata(): Int

    companion object {
        val INSTANCE: CoreLib = Native.load("markdownify_core", CoreLib::class.java)
    }
}

/**
 * C `size_t`: 8 bytes on arm64/x86_64, 4 on the 32-bit ABIs. JNA maps a
 * plain Kotlin Long to a fixed 8 bytes, which would break every struct on
 * armeabi-v7a/x86, so the width comes from the platform.
 */
class SizeT : IntegerType {
    constructor() : super(Native.SIZE_T_SIZE, false)
    constructor(value: Long) : this() { setValue(value) }

    // Kotlin's Number declares these abstract; IntegerType (Java) only
    // supplies int/long/float/double.
    override fun toByte(): Byte = toLong().toByte()
    override fun toShort(): Short = toLong().toShort()
}

/**
 * C `MdStr`: borrowed UTF-8 slice. Empty is {NULL, 0}; never assume a NUL
 * terminator. Layout: 16 bytes on 64-bit, 8 on 32-bit.
 */
@FieldOrder("ptr", "len")
class MdStr() : Structure(), Structure.ByValue {
    @JvmField var ptr: Pointer? = null
    @JvmField var len: SizeT = SizeT()

    constructor(ptr: Pointer?, len: Long) : this() {
        this.ptr = ptr
        this.len = SizeT(len)
    }

    /**
     * Read an MdStr written by the core into [memory] (an MdStr* out param).
     *
     * Deliberately PRIVATE: JNA's Structure.newInstance(Class, Pointer)
     * prefers any public single-Pointer constructor, and the callback FFI
     * setup calls it with PLACEHOLDER_MEMORY (address 0). useMemory() on a
     * ByValue structure then copies from that address and aborts the
     * process (JNI "buf == null" on Android). Use [from] instead.
     */
    private constructor(memory: Pointer) : this() {
        useMemory(memory)
        read()
    }

    /** Copy into a Kotlin String now: the native bytes may die with the callback. */
    fun string(): String {
        val p = ptr ?: return ""
        if (Pointer.nativeValue(p) == 0L) return ""
        val n = len.toLong()
        if (n <= 0L) return ""
        val capped = if (n > Int.MAX_VALUE.toLong()) Int.MAX_VALUE else n.toInt()
        return String(p.getByteArray(0, capped), Charsets.UTF_8)
    }

    /** Exposes Structure's protected fieldOffset for the batch reader. */
    fun offsetOf(field: String): Int = fieldOffset(field)

    /**
     * Write this value into a core-provided `MdStr*` out slot.
     *
     * Writes the two fields straight into the native memory instead of
     * useMemory()+write(): JNA's Structure.write() on a ByValue structure
     * returned from a callback left the out slot untouched (ptr/len stayed
     * zero), so every host engine that returned text looked like it found
     * nothing. Raw field writes are exactly the C layout.
     */
    fun writeTo(memory: Pointer) {
        memory.setPointer(0, ptr)
        if (Native.SIZE_T_SIZE == 8) {
            memory.setLong(Native.POINTER_SIZE.toLong(), len.toLong())
        } else {
            memory.setInt(Native.POINTER_SIZE.toLong(), len.toInt())
        }
    }

    companion object {
        /** Read an MdStr written by the core into [memory] (an MdStr* out slot). */
        fun from(memory: Pointer): MdStr = MdStr(memory)

        /**
         * Borrow [value] for one call: the backing Memory is added to
         * [keepAlive] so it survives until the caller drops the list.
         * Empty maps to the ABI empty string {NULL, 0} and allocates nothing.
         */
        fun of(value: String, keepAlive: MutableList<Any>): MdStr {
            if (value.isEmpty()) return MdStr()
            val bytes = value.toByteArray(Charsets.UTF_8)
            val memory = Memory(bytes.size.toLong())
            memory.write(0, bytes, 0, bytes.size)
            keepAlive.add(memory)
            return MdStr(memory, bytes.size.toLong())
        }
    }
}

/**
 * C `MdBytes`: host-owned byte buffer (raw raster data). Layout mirrors
 * MdStr: pointer + size_t.
 */
@FieldOrder("ptr", "len")
class MdBytes() : Structure() {
    @JvmField var ptr: Pointer? = null
    @JvmField var len: SizeT = SizeT()

    /** Write this value into a core-provided `MdBytes*` out slot (raw fields, see MdStr.writeTo). */
    fun writeTo(memory: Pointer) {
        memory.setPointer(0, ptr)
        if (Native.SIZE_T_SIZE == 8) {
            memory.setLong(Native.POINTER_SIZE.toLong(), len.toLong())
        } else {
            memory.setInt(Native.POINTER_SIZE.toLong(), len.toInt())
        }
    }
}

/** One event inside an [MdBatch]. Layout: 96 bytes on 64-bit. */
@FieldOrder(
    "struct_size", "type", "has_percent", "percent", "message", "text", "output", "error",
    "loggable", "phase", "duration_ms",
)
class MdEvent : Structure() {
    @JvmField var struct_size: Int = 0
    @JvmField var type: Int = 0
    @JvmField var has_percent: Int = 0
    @JvmField var percent: Float = 0f
    @JvmField var message: MdStr = MdStr()
    @JvmField var text: MdStr = MdStr()
    @JvmField var output: MdStr = MdStr()
    @JvmField var error: MdStr = MdStr()
    @JvmField var loggable: Int = 0
    @JvmField var phase: Int = 0
    @JvmField var duration_ms: Int = 0

    fun offsetOf(field: String): Int = fieldOffset(field)
}

/** One coalesced delivery unit. Layout: 96 bytes on 64-bit. */
@FieldOrder(
    "struct_size", "abi_version", "job_id", "state", "event_count", "events", "output",
    "phase", "engine_kind", "engine_label", "status_detail", "word_count", "is_terminal",
)
class MdBatch : Structure() {
    @JvmField var struct_size: Int = 0
    @JvmField var abi_version: Int = 0
    @JvmField var job_id: Long = 0
    @JvmField var state: Int = 0
    @JvmField var event_count: Int = 0
    @JvmField var events: Pointer? = null
    @JvmField var output: MdStr = MdStr()
    @JvmField var phase: Int = 0
    @JvmField var engine_kind: Int = 0
    @JvmField var engine_label: MdStr = MdStr()
    @JvmField var status_detail: MdStr = MdStr()
    @JvmField var word_count: Int = 0
    @JvmField var is_terminal: Int = 0

    fun offsetOf(field: String): Int = fieldOffset(field)
}

/** Folder summary; summary/error are owned by the caller (md_str_free). */
@FieldOrder("struct_size", "converted", "failed", "skipped", "summary", "error")
class MdFolderReport : Structure() {
    @JvmField var struct_size: Int = 0
    @JvmField var converted: Int = 0
    @JvmField var failed: Int = 0
    @JvmField var skipped: Int = 0
    @JvmField var summary: MdStr = MdStr()
    @JvmField var error: MdStr = MdStr()
}

/**
 * Classification of one path (MdFileClass). All fields are int32 (booleans
 * are 0/1); layout is 40 bytes, align 4, on every ABI.
 */
@FieldOrder(
    "struct_size", "supported", "category", "kind", "checkpointable",
    "plain_text", "is_image", "is_video", "is_audio", "is_folder",
)
class MdFileClass : Structure() {
    @JvmField var struct_size: Int = 0
    @JvmField var supported: Int = 0
    @JvmField var category: Int = 0
    @JvmField var kind: Int = 0
    @JvmField var checkpointable: Int = 0
    @JvmField var plain_text: Int = 0
    @JvmField var is_image: Int = 0
    @JvmField var is_video: Int = 0
    @JvmField var is_audio: Int = 0
    @JvmField var is_folder: Int = 0
}

/** Platform/engine facts for the Settings UI (MdCapabilities). 28 bytes, align 4. */
@FieldOrder(
    "struct_size", "abi_version", "has_ocr", "has_speech",
    "has_pdf_renderer", "has_media_metadata", "has_ai_reflow",
)
class MdCapabilities : Structure() {
    @JvmField var struct_size: Int = 0
    @JvmField var abi_version: Int = 0
    @JvmField var has_ocr: Int = 0
    @JvmField var has_speech: Int = 0
    @JvmField var has_pdf_renderer: Int = 0
    @JvmField var has_media_metadata: Int = 0
    @JvmField var has_ai_reflow: Int = 0
}

/** ABI probe filled by md_layout(). */
@FieldOrder(
    "struct_size", "abi_version",
    "str_size", "str_align",
    "event_size", "event_align",
    "batch_size", "batch_align",
    "folder_report_size", "folder_report_align",
)
class MdLayout : Structure() {
    @JvmField var struct_size: Int = 0
    @JvmField var abi_version: Int = 0
    @JvmField var str_size: Int = 0
    @JvmField var str_align: Int = 0
    @JvmField var event_size: Int = 0
    @JvmField var event_align: Int = 0
    @JvmField var batch_size: Int = 0
    @JvmField var batch_align: Int = 0
    @JvmField var folder_report_size: Int = 0
    @JvmField var folder_report_align: Int = 0
}

// Host engine callbacks write host-allocated (ptr, len) pairs into the
// core's out params. The buffers MUST come from malloc, never from JNA's
// Memory: the core frees them exactly once via HostFreeCallback, and JNA's
// Cleaner would free a Memory-backed buffer again (double free / heap
// corruption). See NativeEngines.
interface HostFreeCallback : Callback {
    fun invoke(ptr: Pointer?, len: SizeT)
}

interface OcrCallback : Callback {
    fun invoke(path: MdStr, ctx: Pointer?, outText: Pointer?, outError: Pointer?): Int
}

interface SegmentCallback : Callback {
    fun invoke(segCtx: Pointer?, text: MdStr, isFinal: Int)
}

interface TranscriberCallback : Callback {
    fun invoke(
        path: MdStr,
        ctx: Pointer?,
        segmentCallback: SegmentCallback,
        segmentCtx: Pointer?,
        outText: Pointer?,
        outError: Pointer?,
    ): Int
}

/** Rasterizes one PDF page (raw PNG bytes); OCR happens in the core. */
interface PdfRenderCallback : Callback {
    fun invoke(path: MdStr, page: Int, ctx: Pointer?, outPng: Pointer?, outError: Pointer?): Int
}

/** Extracts a Markdown metadata section for one media file. */
interface MediaMetadataCallback : Callback {
    fun invoke(path: MdStr, ctx: Pointer?, outText: Pointer?, outError: Pointer?): Int
}

/**
 * Push-delivery sink (core/src/events.rs, ffi.rs): receives one coalesced
 * typed batch for every job. Runs on the core's single dispatcher thread
 * (a native thread JNA attaches to the JVM), one call at a time, never
 * under a core lock. [batch] and every MdStr it reaches are borrowed for
 * this call only: copy them (see [CoreBridge.readBatch]) before returning.
 * Never call any md_* function, block, or touch Compose/UI state here.
 */
interface EventCallback : Callback {
    fun invoke(ctx: Pointer?, batch: Pointer?)
}

/** Copied event: strings are already Kotlin-owned. */
data class CoreEvent(
    val type: Int,
    val hasPercent: Boolean,
    val percent: Float,
    val message: String,
    val text: String,
    val output: String,
    val error: String,
    val loggable: Boolean,
    val phase: Int,
    /** Milliseconds since the job's previous milestone (engine events). */
    val durationMs: Long,
)

/** Copied batch, safe to hand to another thread. */
data class CoreBatch(
    val jobId: Long,
    val state: Int,
    val events: List<CoreEvent>,
    val output: String,
    val phase: Int,
    val engineKind: Int,
    val engineLabel: String,
    val statusDetail: String,
    val wordCount: Int,
    val isTerminal: Boolean,
) {
    companion object {
        // MdState
        const val STATE_QUEUED = 0
        const val STATE_RUNNING = 1
        const val STATE_SUCCEEDED = 2
        const val STATE_FAILED = 3
        const val STATE_CANCELLED = 4

        // MdEventType
        const val EVENT_PROGRESS = 0
        const val EVENT_OUTPUT_DELTA = 1
        const val EVENT_COMPLETED = 2
        const val EVENT_FAILED = 3
        const val EVENT_CANCELLED = 4

        // MdJobPhase (REFLOW is host-only; the core never emits it)
        const val PHASE_QUEUED = 0
        const val PHASE_RUNNING = 1
        const val PHASE_OCR = 2
        const val PHASE_SPEECH = 3
        const val PHASE_CAPTIONS = 4
        const val PHASE_REFLOW = 5
        const val PHASE_DONE = 6
        const val PHASE_FAILED = 7
        const val PHASE_CANCELLED = 8
        const val PHASE_UNKNOWN = -1

        // MdEngineKind
        const val ENGINE_NONE = 0
        const val ENGINE_OCR = 1
        const val ENGINE_SPEECH = 2
        const val ENGINE_CAPTIONS = 3
        const val ENGINE_RICH_TEXT = 4
        const val ENGINE_CONTACTS = 5
        const val ENGINE_TEXT = 6
        const val ENGINE_PDF_TEXT = 7
        const val ENGINE_PDF_RENDER = 8
        const val ENGINE_OTHER = 9

        /** Short English phase label; the UI localizes on top of it. */
        fun phaseLabel(phase: Int): String = when (phase) {
            PHASE_QUEUED -> "Queued"
            PHASE_RUNNING -> "Converting"
            PHASE_OCR -> "Recognizing text"
            PHASE_SPEECH -> "Transcribing"
            PHASE_CAPTIONS -> "Reading captions"
            PHASE_REFLOW -> "Reflowing"
            PHASE_DONE -> "Done"
            PHASE_FAILED -> "Failed"
            PHASE_CANCELLED -> "Cancelled"
            else -> ""
        }

        /** Fallback label when the producer's engine_label is empty. */
        fun engineKindLabel(kind: Int): String = when (kind) {
            ENGINE_OCR -> "OCR"
            ENGINE_SPEECH -> "Speech"
            ENGINE_CAPTIONS -> "Captions"
            ENGINE_RICH_TEXT -> "Rich text"
            ENGINE_CONTACTS -> "Contacts"
            ENGINE_TEXT -> "Text"
            ENGINE_PDF_TEXT -> "PDF text"
            ENGINE_PDF_RENDER -> "PDF render"
            ENGINE_OTHER -> "Other"
            else -> ""
        }

        /** Terminal states, only used when a short producer omits is_terminal. */
        fun stateIsTerminal(state: Int): Boolean =
            state == STATE_SUCCEEDED || state == STATE_FAILED || state == STATE_CANCELLED
    }
}

/** Folder conversion summary with owned strings already released. */
data class FolderReportResult(
    val converted: Int,
    val failed: Int,
    val skipped: Int,
    val summary: String,
    val error: String,
)

/**
 * Copied MdFileClass: what the core knows about one path. Use the KIND_*
 * tags for labels/icons; the category is the Settings toggle category and
 * the flags drive previews and pause/resume.
 */
data class FileClass(
    val supported: Boolean,
    val category: Int,
    val kind: Int,
    val checkpointable: Boolean,
    val plainText: Boolean,
    val isImage: Boolean,
    val isVideo: Boolean,
    val isAudio: Boolean,
    val isFolder: Boolean,
) {
    companion object {
        // MdCategory
        const val CATEGORY_DOCUMENT = 0
        const val CATEGORY_IMAGE = 1
        const val CATEGORY_AUDIO = 2
        const val CATEGORY_ARCHIVE = 3
        const val CATEGORY_TEXT = 4
        const val CATEGORY_DATA = 5

        // MdFileKind
        const val KIND_TEXT = 0
        const val KIND_MARKUP = 1
        const val KIND_DATA = 2
        const val KIND_DOCUMENT = 3
        const val KIND_SPREADSHEET = 4
        const val KIND_SLIDES = 5
        const val KIND_IMAGE = 6
        const val KIND_AUDIO = 7
        const val KIND_VIDEO = 8
        const val KIND_ARCHIVE = 9
        const val KIND_DATABASE = 10
        const val KIND_FOLDER = 11
        const val KIND_OTHER = 12
    }
}

/** Copied MdCapabilities: engines available on this device. */
data class Capabilities(
    val hasOcr: Boolean,
    val hasSpeech: Boolean,
    val hasPdfRenderer: Boolean,
    val hasMediaMetadata: Boolean,
    val hasAiReflow: Boolean,
)

object CoreBridge {
    val lib: CoreLib = CoreLib.INSTANCE

    /**
     * True when the native core loaded and answers. The library is loaded
     * lazily on first use, so a missing .so otherwise surfaces only as a
     * swallowed runCatching failure deep inside a conversion.
     */
    val isAvailable: Boolean by lazy { abiVersion() != 0 }

    /** One log line per process for a producer/consumer ABI mismatch. */
    @Volatile
    private var abiMismatchLogged = false

    /**
     * Strong reference to the registered sink. JNA holds callback objects
     * weakly; without this the EventCallback could be collected while the
     * core dispatcher still calls it (JobStore also keeps its own field).
     */
    private var eventCallbackRef: EventCallback? = null

    // ---- Version / layout ----

    fun version(): String = runCatching {
        val v = lib.md_version()
        try { v.string() } finally { lib.md_str_free(v) }
    }.getOrDefault("")

    private val abiVersionCached: Int by lazy {
        runCatching { lib.md_abi_version() }.getOrDefault(0)
    }

    fun abiVersion(): Int = abiVersionCached

    /**
     * Debug cross-check of the JNA struct layout against the core's
     * md_layout probe. A mismatch means a field/offset is wrong for this
     * ABI (typically a 32-bit size_t or pointer alignment issue).
     */
    fun checkLayout() {
        runCatching {
            val probe = MdLayout()
            probe.struct_size = probe.size()
            probe.write()
            if (lib.md_layout(probe) != 0) {
                Log.e("CoreBridge", "md_layout returned an error")
                return
            }
            probe.read()
            val actual = linkedMapOf(
                "MdStr" to MdStr().size(),
                "MdEvent" to MdEvent().size(),
                "MdBatch" to MdBatch().size(),
                "MdFolderReport" to MdFolderReport().size(),
            )
            val expected = linkedMapOf(
                "MdStr" to probe.str_size,
                "MdEvent" to probe.event_size,
                "MdBatch" to probe.batch_size,
                "MdFolderReport" to probe.folder_report_size,
            )
            for ((name, want) in expected) {
                val got = actual[name]
                if (got != want) {
                    Log.e(
                        "CoreBridge",
                        "ABI layout mismatch for $name: JNA=$got core=$want " +
                            "(abi=${probe.abi_version}, pointer=${Native.POINTER_SIZE}, size_t=${Native.SIZE_T_SIZE})",
                    )
                }
            }
        }.onFailure { Log.e("CoreBridge", "md_layout probe failed", it) }
    }

    // ---- Event callback ----

    fun setEventCallback(cb: EventCallback?): Boolean {
        eventCallbackRef = cb
        val status = runCatching { lib.md_set_event_callback(cb, null) }.getOrElse { -1 }
        if (status != 0 && eventCallbackRef === cb) eventCallbackRef = null
        return status == 0
    }

    /** Remove the push sink; blocks until the dispatcher stopped. */
    fun clearEventCallback() {
        runCatching { lib.md_clear_event_callback() }
        eventCallbackRef = null
    }

    // ---- Batch reading (callback thread) ----

    private val offsets: BatchOffsets by lazy { BatchOffsets() }

    /**
     * Copy one MdBatch (and its MdEvent array) out of native memory into
     * plain Kotlin. Reads fields by pointer offset: JNA's nested
     * Structure.read() per event costs ~8x more (270 ms vs 34 ms for 20k
     * events). All strings are copied before returning; nothing borrowed
     * is freed.
     */
    fun readBatch(batch: Pointer): CoreBatch {
        val off = offsets
        // The producer's struct_size gates every appended field: a shorter
        // producer must never be read past its own layout.
        val batchSize = batch.getInt(0)
        // Advisory ABI cross-check: a producer built against a different
        // ABI version may append fields we read at the wrong offsets.
        val batchAbi = batch.getInt(off.batchAbiVersion.toLong())
        val nativeAbi = abiVersion()
        if (batchAbi != 0 && nativeAbi != 0 && batchAbi != nativeAbi && !abiMismatchLogged) {
            abiMismatchLogged = true
            Log.e("CoreBridge", "Event batch ABI $batchAbi != native ABI $nativeAbi")
        }
        val jobId = batch.getLong(off.batchJobId.toLong())
        val state = batch.getInt(off.batchState.toLong())
        val count = batch.getInt(off.batchEventCount.toLong())
        val eventsPtr = batch.getPointer(off.batchEvents.toLong())
        val output = readStrIf(batch, batchSize, off.batchOutput)
        val phase = readIntIf(batch, batchSize, off.batchPhase) ?: CoreBatch.PHASE_UNKNOWN
        val engineKind = readIntIf(batch, batchSize, off.batchEngineKind) ?: CoreBatch.ENGINE_NONE
        val engineLabel = readStrIf(batch, batchSize, off.batchEngineLabel)
        val statusDetail = readStrIf(batch, batchSize, off.batchStatusDetail)
        // word_count is a uint32 in the ABI: clamp like the Windows bridge.
        val wordCount = readIntIf(batch, batchSize, off.batchWordCount)
            ?.let { if (it < 0) Int.MAX_VALUE else it } ?: 0
        val isTerminal = readIntIf(batch, batchSize, off.batchIsTerminal)?.let { it != 0 }
            ?: CoreBatch.stateIsTerminal(state)
        val events: List<CoreEvent> =
            if (eventsPtr == null || count <= 0) {
                emptyList()
            } else {
                // The producer's MdEvent size is the array stride; ours is
                // only a fallback when struct_size is absent.
                val firstSize = eventsPtr.getInt(0)
                val stride = if (firstSize > 0) firstSize else off.eventSize
                (0 until count).map { i ->
                    val e = eventsPtr.share(i.toLong() * stride)
                    val eventSize = e.getInt(0)
                    CoreEvent(
                        type = e.getInt(off.eventType.toLong()),
                        hasPercent = e.getInt(off.eventHasPercent.toLong()) != 0,
                        percent = e.getFloat(off.eventPercent.toLong()),
                        message = readStr(e, off.eventMessage),
                        text = readStr(e, off.eventText),
                        output = readStr(e, off.eventOutput),
                        error = readStr(e, off.eventError),
                        loggable = readIntIf(e, eventSize, off.eventLoggable)?.let { it != 0 } ?: false,
                        phase = readIntIf(e, eventSize, off.eventPhase) ?: CoreBatch.PHASE_UNKNOWN,
                        durationMs = readIntIf(e, eventSize, off.eventDurationMs)
                            ?.toLong()?.and(0xFFFF_FFFFL) ?: 0L,
                    )
                }
            }
        return CoreBatch(
            jobId = jobId,
            state = state,
            events = events,
            output = output,
            phase = phase,
            engineKind = engineKind,
            engineLabel = engineLabel,
            statusDetail = statusDetail,
            wordCount = wordCount,
            isTerminal = isTerminal,
        )
    }

    /** An appended int32 field, present only if the producer wrote it. */
    private fun readIntIf(base: Pointer, structSize: Int, offset: Int): Int? =
        if (structSize >= offset + Int.SIZE_BYTES) base.getInt(offset.toLong()) else null

    /** An appended MdStr field; copied immediately like every batch string. */
    private fun readStrIf(base: Pointer, structSize: Int, offset: Int): String =
        if (structSize >= offset + offsets.strSize) readStr(base, offset) else ""

    private fun readStr(base: Pointer, offset: Int): String {
        val ptr = base.getPointer(offset.toLong()) ?: return ""
        if (Pointer.nativeValue(ptr) == 0L) return ""
        val len = readSizeT(base, offset + offsets.strLen)
        if (len <= 0L) return ""
        val capped = if (len > Int.MAX_VALUE.toLong()) Int.MAX_VALUE else len.toInt()
        return String(ptr.getByteArray(0, capped), Charsets.UTF_8)
    }

    private fun readSizeT(base: Pointer, offset: Int): Long =
        if (Native.SIZE_T_SIZE == 8) {
            base.getLong(offset.toLong())
        } else {
            base.getInt(offset.toLong()).toLong() and 0xFFFFFFFFL
        }

    /** Field offsets, computed once from JNA's own struct layout. */
    private class BatchOffsets {
        val strSize: Int
        val strLen: Int
        val eventSize: Int
        val eventType: Int
        val eventHasPercent: Int
        val eventPercent: Int
        val eventMessage: Int
        val eventText: Int
        val eventOutput: Int
        val eventError: Int
        val eventLoggable: Int
        val eventPhase: Int
        val eventDurationMs: Int
        val batchAbiVersion: Int
        val batchJobId: Int
        val batchState: Int
        val batchEventCount: Int
        val batchEvents: Int
        val batchOutput: Int
        val batchPhase: Int
        val batchEngineKind: Int
        val batchEngineLabel: Int
        val batchStatusDetail: Int
        val batchWordCount: Int
        val batchIsTerminal: Int

        init {
            val s = MdStr()
            s.size()
            strSize = s.size()
            strLen = s.offsetOf("len")

            val e = MdEvent()
            eventSize = e.size()
            eventType = e.offsetOf("type")
            eventHasPercent = e.offsetOf("has_percent")
            eventPercent = e.offsetOf("percent")
            eventMessage = e.offsetOf("message")
            eventText = e.offsetOf("text")
            eventOutput = e.offsetOf("output")
            eventError = e.offsetOf("error")
            eventLoggable = e.offsetOf("loggable")
            eventPhase = e.offsetOf("phase")
            eventDurationMs = e.offsetOf("duration_ms")

            val b = MdBatch()
            b.size()
            batchAbiVersion = b.offsetOf("abi_version")
            batchJobId = b.offsetOf("job_id")
            batchState = b.offsetOf("state")
            batchEventCount = b.offsetOf("event_count")
            batchEvents = b.offsetOf("events")
            batchOutput = b.offsetOf("output")
            batchPhase = b.offsetOf("phase")
            batchEngineKind = b.offsetOf("engine_kind")
            batchEngineLabel = b.offsetOf("engine_label")
            batchStatusDetail = b.offsetOf("status_detail")
            batchWordCount = b.offsetOf("word_count")
            batchIsTerminal = b.offsetOf("is_terminal")
        }
    }

    // ---- Jobs ----

    fun startConversion(path: String): Long? = runCatching {
        val keep = mutableListOf<Any>()
        val id = lib.md_start_conversion(MdStr.of(path, keep))
        if (id != 0L) id else null
    }.getOrNull()

    fun startFolderConversion(input: String, output: String): Long? = runCatching {
        val keep = mutableListOf<Any>()
        val id = lib.md_start_folder_conversion(
            MdStr.of(input, keep),
            MdStr.of(output, keep),
        )
        if (id != 0L) id else null
    }.getOrNull()

    fun cancel(jobId: Long) { runCatching { lib.md_cancel_conversion(jobId) } }
    fun pause(jobId: Long) { runCatching { lib.md_pause_conversion(jobId) } }
    fun resume(jobId: Long) { runCatching { lib.md_resume_conversion(jobId) } }
    fun forget(jobId: Long) { runCatching { lib.md_forget_conversion(jobId) } }

    // ---- Settings ----

    fun setSpeechEngine(mode: String): Boolean = runCatching {
        val keep = mutableListOf<Any>()
        lib.md_set_speech_engine(MdStr.of(mode, keep)) == 0
    }.getOrDefault(false)

    fun setOcrEngine(mode: String): Boolean = runCatching {
        val keep = mutableListOf<Any>()
        lib.md_set_ocr_engine(MdStr.of(mode, keep)) == 0
    }.getOrDefault(false)

    fun setParserEngine(kind: String, mode: String): Boolean = runCatching {
        val keep = mutableListOf<Any>()
        lib.md_set_parser_engine(MdStr.of(kind, keep), MdStr.of(mode, keep)) == 0
    }.getOrDefault(false)

    fun setCategoryEnabled(category: String, enabled: Boolean): Boolean = runCatching {
        val keep = mutableListOf<Any>()
        lib.md_set_category_enabled(MdStr.of(category, keep), if (enabled) 1 else 0) == 0
    }.getOrDefault(false)

    fun setFormatEnrichment(format: String, enabled: Boolean): Boolean = runCatching {
        val keep = mutableListOf<Any>()
        lib.md_set_format_enrichment(MdStr.of(format, keep), if (enabled) 1 else 0) == 0
    }.getOrDefault(false)

    /** Null when the core is unavailable; false when the router rejects the path. */
    fun isSupported(path: String): Boolean? = runCatching {
        val keep = mutableListOf<Any>()
        lib.md_is_supported(MdStr.of(path, keep)) != 0
    }.getOrNull()

    // ---- Classification / capabilities ----

    /** Null when the core (or this ABI's md_classify) is unavailable. */
    fun classify(path: String): FileClass? = runCatching {
        val keep = mutableListOf<Any>()
        val out = MdFileClass()
        out.struct_size = out.size()
        out.write()
        if (lib.md_classify(MdStr.of(path, keep), out) != 0) return@runCatching null
        out.read()
        FileClass(
            supported = out.supported != 0,
            category = out.category,
            kind = out.kind,
            checkpointable = out.checkpointable != 0,
            plainText = out.plain_text != 0,
            isImage = out.is_image != 0,
            isVideo = out.is_video != 0,
            isAudio = out.is_audio != 0,
            isFolder = out.is_folder != 0,
        )
    }.getOrNull()

    /** Null when the core (or this ABI's md_capabilities) is unavailable. */
    fun capabilities(): Capabilities? = runCatching {
        val out = MdCapabilities()
        out.struct_size = out.size()
        out.write()
        if (lib.md_capabilities(out) != 0) return@runCatching null
        out.read()
        Capabilities(
            hasOcr = out.has_ocr != 0,
            hasSpeech = out.has_speech != 0,
            hasPdfRenderer = out.has_pdf_renderer != 0,
            hasMediaMetadata = out.has_media_metadata != 0,
            hasAiReflow = out.has_ai_reflow != 0,
        )
    }.getOrNull()

    // ---- Synchronous conversions ----

    fun convertSync(path: String): String? = runCatching {
        val keep = mutableListOf<Any>()
        withOutStr { out ->
            withOutStr { err ->
                val status = lib.md_convert_sync(MdStr.of(path, keep), out, err)
                val outValue = MdStr.from(out)
                val errValue = MdStr.from(err)
                try {
                    if (status == 0) outValue.string().ifEmpty { null } else null
                } finally {
                    lib.md_str_free(outValue)
                    lib.md_str_free(errValue)
                }
            }
        }
    }.getOrNull()

    fun reflow(text: String): String = runCatching {
        val keep = mutableListOf<Any>()
        withOutStr { out ->
            val status = lib.md_reflow(MdStr.of(text, keep), out)
            val result = takeOut(out)
            if (status == 0) result ?: text else text
        }
    }.getOrDefault(text)

    fun convertFolderSync(input: String, output: String): FolderReportResult? = runCatching {
        val keep = mutableListOf<Any>()
        val report = MdFolderReport()
        report.struct_size = report.size()
        report.write()
        lib.md_convert_folder_sync(MdStr.of(input, keep), MdStr.of(output, keep), report)
        report.read()
        try {
            FolderReportResult(
                converted = report.converted,
                failed = report.failed,
                skipped = report.skipped,
                summary = report.summary.string(),
                error = report.error.string(),
            )
        } finally {
            lib.md_str_free(report.summary)
            lib.md_str_free(report.error)
        }
    }.getOrNull()

    // ---- Host engines ----

    fun registerOcr(cb: OcrCallback?, freeFn: HostFreeCallback?): Boolean =
        runCatching { lib.md_register_ocr(cb, freeFn, null) == 0 }.getOrDefault(false)

    fun registerTranscriber(cb: TranscriberCallback?, freeFn: HostFreeCallback?): Boolean =
        runCatching { lib.md_register_transcriber(cb, freeFn, null) == 0 }.getOrDefault(false)

    fun registerPdfRenderer(cb: PdfRenderCallback?, freeFn: HostFreeCallback?): Boolean =
        runCatching { lib.md_register_pdf_renderer(cb, freeFn, null) == 0 }.getOrDefault(false)

    fun registerMediaMetadata(cb: MediaMetadataCallback?, freeFn: HostFreeCallback?): Boolean =
        runCatching { lib.md_register_media_metadata(cb, freeFn, null) == 0 }.getOrDefault(false)

    fun unregisterOcr() { runCatching { lib.md_unregister_ocr() } }
    fun unregisterTranscriber() { runCatching { lib.md_unregister_transcriber() } }
    fun unregisterPdfRenderer() { runCatching { lib.md_unregister_pdf_renderer() } }
    fun unregisterMediaMetadata() { runCatching { lib.md_unregister_media_metadata() } }

    // ---- Out-string helpers ----

    /**
     * Allocate a zeroed MdStr* out slot and run [block] with it. Whatever
     * the core writes is owned by the caller and must be released with
     * md_str_free exactly once (a no-op for {NULL, 0}); see [takeOut].
     */
    private inline fun <T> withOutStr(block: (Pointer) -> T): T {
        val memory = Memory(MdStr().size().toLong())
        memory.clear()
        return block(memory)
    }

    private fun takeOut(memory: Pointer): String? {
        val value = MdStr.from(memory)
        return try {
            value.string().ifEmpty { null }
        } finally {
            lib.md_str_free(value)
        }
    }
}
