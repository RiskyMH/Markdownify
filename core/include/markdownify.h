/*
 * markdownify.h - C ABI v1 of markdownify-core.
 *
 * The implementation is core/src/ffi.rs; this header is the contract.
 *
 * ABI CONTRACT
 * ------------
 * Versioning
 *   - MD_ABI_VERSION (1) is returned by md_abi_version() and echoed in
 *     every MdBatch. Structs are forward-compatible: the first field is
 *     always uint32_t struct_size, set by the producer to the byte size
 *     it wrote. Consumers must ignore bytes beyond the struct_size they
 *     know; producers must not require a larger struct than the caller
 *     advertised. No struct is packed.
 *
 * Strings (MdStr)
 *   - UTF-8, NOT NUL-terminated, and may contain embedded NULs: always
 *     use ptr + len. Empty is {NULL, 0}.
 *   - Input strings are BORROWED for the duration of the call only; the
 *     caller keeps ownership and must keep them alive until it returns.
 *   - Output strings (MdStr* out/err, MdFolderReport.summary/error,
 *     md_version()) are OWNED by the caller and must be released with
 *     md_str_free(). MdStr values inside MdBatch/MdEvent are BORROWED
 *     for the duration of the callback only: copy them if they must
 *     outlive it.
 *
 * Threading and callbacks
 *   - Async jobs run on core worker threads; md_* job calls are
 *     thread-safe. md_start_* return a nonzero job id, or 0 on invalid
 *     input.
 *   - MdEventCallback runs on ONE core-owned dispatcher thread, one
 *     batch at a time, never while a core lock is held. It must not
 *     block (a slow callback stalls every job's events).
 *   - NO RE-ENTRANCY: a callback must not call any md_* function. After
 *     a terminal batch, call md_forget_conversion() for that job from a
 *     non-callback thread.
 *   - md_clear_event_callback() blocks until the dispatcher stopped and
 *     no callback is in flight, so teardown after it returns is safe.
 *   - Polling (Rust API) and push delivery must not be mixed per job.
 *
 * Status
 *   - Functions returning int32_t return an MdStatus value (0 = OK).
 *     On failure, optional output strings are set to empty and, when an
 *     MdStr* err is provided, to an owned message.
 *
 * Host engines
 *   - The md_register_* engine callbacks are typed (no JSON): paths and
 *     segment text cross as MdStr, and results are written into out
 *     parameters as host-allocated (ptr, len) pairs.
 *   - On MD_OK the out field (MdStr* out_text / MdBytes* out_png) is
 *     host-allocated: the core copies it and then frees it exactly once
 *     through the registered MdHostFree(ptr, len).
 *   - On failure out_error is host-allocated and released the same way.
 *   - Segment text is borrowed for the call only; the core never frees
 *     it.
 *   - Callbacks run on a Rust worker thread and must not re-enter the
 *     core (no md_* calls from inside a callback).
 */

#ifndef MARKDOWNIFY_H
#define MARKDOWNIFY_H

#include <stddef.h>
#include <stdint.h>

#ifdef _WIN32
#  define MD_CALL __cdecl
#else
#  define MD_CALL
#endif

#ifdef __cplusplus
extern "C" {
#endif

#define MD_ABI_VERSION 1u

/* ---- Status codes (frozen) ---- */
typedef enum MdStatus {
    MD_OK = 0,
    MD_ERR_INVALID_ARGUMENT = 1,
    MD_ERR_UNKNOWN_JOB = 2,
    MD_ERR_UNSUPPORTED = 3,
    MD_ERR_ABI_MISMATCH = 4,
    MD_ERR_CONVERSION = 5,
    MD_ERR_IO = 6
} MdStatus;

/* ---- Event tags (frozen) ---- */
typedef enum MdEventType {
    MD_EVENT_PROGRESS = 0,
    MD_EVENT_OUTPUT_DELTA = 1,
    MD_EVENT_COMPLETED = 2,
    MD_EVENT_FAILED = 3,
    MD_EVENT_CANCELLED = 4
} MdEventType;

/* ---- Job states (frozen) ---- */
typedef enum MdState {
    MD_STATE_QUEUED = 0,
    MD_STATE_RUNNING = 1,
    MD_STATE_SUCCEEDED = 2,
    MD_STATE_FAILED = 3,
    MD_STATE_CANCELLED = 4
} MdState;

/* ---- File kinds (frozen; mirrors modes::FileKind) ---- */
typedef enum MdFileKind {
    MD_KIND_TEXT = 0,
    MD_KIND_MARKUP = 1,
    MD_KIND_DATA = 2,
    MD_KIND_DOCUMENT = 3,
    MD_KIND_SPREADSHEET = 4,
    MD_KIND_SLIDES = 5,
    MD_KIND_IMAGE = 6,
    MD_KIND_AUDIO = 7,
    MD_KIND_VIDEO = 8,
    MD_KIND_ARCHIVE = 9,
    MD_KIND_DATABASE = 10,
    MD_KIND_FOLDER = 11,
    MD_KIND_OTHER = 12
} MdFileKind;

/* ---- Settings categories (frozen; mirrors modes::Category) ---- */
typedef enum MdCategory {
    MD_CAT_DOCUMENT = 0,
    MD_CAT_IMAGE = 1,
    MD_CAT_AUDIO = 2,
    MD_CAT_ARCHIVE = 3,
    MD_CAT_TEXT = 4,
    MD_CAT_DATA = 5
} MdCategory;

/*
 * ---- Engine kinds (mirrors modes::EngineKind) ----
 * Which engine produced the text. The label string that ships next to
 * it (MdBatch.engine_label) is human-readable English; the HOST maps
 * the kind to a localized label for display.
 */
typedef enum MdEngineKind {
    MD_ENGINE_NONE = 0,
    MD_ENGINE_OCR = 1,
    MD_ENGINE_SPEECH = 2,
    MD_ENGINE_CAPTIONS = 3,
    MD_ENGINE_RICH_TEXT = 4,
    MD_ENGINE_CONTACTS = 5,
    MD_ENGINE_TEXT = 6,
    MD_ENGINE_PDF_TEXT = 7,
    MD_ENGINE_PDF_RENDER = 8,
    MD_ENGINE_OTHER = 9
} MdEngineKind;

/*
 * ---- Job phases (mirrors modes::JobPhase) ----
 * The core derives these; the HOST maps them to localized labels.
 * MD_PHASE_REFLOW is host-only/reserved: the core never emits it (a
 * host running its own AI reflow step may show it).
 */
typedef enum MdJobPhase {
    MD_PHASE_QUEUED = 0,
    MD_PHASE_RUNNING = 1,
    MD_PHASE_OCR = 2,
    MD_PHASE_SPEECH = 3,
    MD_PHASE_CAPTIONS = 4,
    MD_PHASE_REFLOW = 5,
    MD_PHASE_DONE = 6,
    MD_PHASE_FAILED = 7,
    MD_PHASE_CANCELLED = 8
} MdJobPhase;

/* Borrowed UTF-8 slice; see the contract above. */
typedef struct MdStr {
    const char *ptr;
    size_t len;
} MdStr;

/*
 * Host-owned byte buffer (raw raster data, e.g. a rendered PDF page as
 * PNG). Released by the host free callback registered with the engine.
 */
typedef struct MdBytes {
    uint8_t *ptr;
    size_t len;
} MdBytes;

/*
 * One event. type is an MdEventType. has_percent != 0 means percent is
 * meaningful (progress only); percent is otherwise 0.
 *
 * loggable is 1 when the core decided this event belongs in the
 * Activity log (milestones and percent-bearing progress; never volatile
 * transcription partials or text deltas) - the host only applies its
 * display cap. phase is the MdJobPhase at delivery time.
 */
typedef struct MdEvent {
    uint32_t struct_size;
    int32_t type;
    int32_t has_percent;
    float percent;
    MdStr message;
    MdStr text;
    MdStr output;
    MdStr error;
    int32_t loggable;
    int32_t phase;
    /* Milliseconds since the job's previous milestone for an engine
     * event (saturates at UINT32_MAX); 0 for every other event.
     * Guarded by struct_size for forward compatibility. */
    uint32_t duration_ms;
} MdEvent;

/*
 * One coalesced delivery unit. state is an MdState; events points at
 * event_count entries (may be NULL when event_count is 0); output is
 * the terminal Markdown snapshot (empty until the terminal batch).
 * Every string is borrowed for the callback only.
 *
 * Extended view fields:
 *   phase         MdJobPhase of the job view.
 *   engine_kind   MdEngineKind of the winning engine.
 *   engine_label  Engine name (localize by kind on the host).
 *   status_detail Latest status/progress detail.
 *   word_count    Words in output; terminal batches only, else 0.
 *   is_terminal   1 when state is SUCCEEDED/FAILED/CANCELLED.
 * engine_label and status_detail are owned by the batch and valid for
 * the whole callback, like every other string here.
 */
typedef struct MdBatch {
    uint32_t struct_size;
    uint32_t abi_version;
    uint64_t job_id;
    int32_t state;
    uint32_t event_count;
    const MdEvent *events;
    MdStr output;
    int32_t phase;
    int32_t engine_kind;
    MdStr engine_label;
    MdStr status_detail;
    uint32_t word_count;
    int32_t is_terminal;
} MdBatch;

/* Folder summary; summary/error are owned by the caller. */
typedef struct MdFolderReport {
    uint32_t struct_size;
    uint32_t converted;
    uint32_t failed;
    uint32_t skipped;
    MdStr summary;
    MdStr error;
} MdFolderReport;

/*
 * Classification of one path. category is an MdCategory, kind is an
 * MdFileKind; every int32_t boolean is 0 or 1. struct_size is
 * append-only like every other struct.
 */
typedef struct MdFileClass {
    uint32_t struct_size;
    int32_t supported;
    int32_t category;
    int32_t kind;
    int32_t checkpointable;
    int32_t plain_text;
    int32_t is_image;
    int32_t is_video;
    int32_t is_audio;
    int32_t is_folder;
} MdFileClass;

/*
 * Platform/engine facts for Settings UIs. has_ai_reflow means the
 * Apple Foundation Models shim is compiled in; the core cannot know
 * whether the model is available at runtime.
 */
typedef struct MdCapabilities {
    uint32_t struct_size;
    uint32_t abi_version;
    int32_t has_ocr;
    int32_t has_speech;
    int32_t has_pdf_renderer;
    int32_t has_media_metadata;
    int32_t has_ai_reflow;
} MdCapabilities;

/* ABI probe filled by md_layout(). */
typedef struct MdLayout {
    uint32_t struct_size;
    uint32_t abi_version;
    uint32_t str_size;
    uint32_t str_align;
    uint32_t event_size;
    uint32_t event_align;
    uint32_t batch_size;
    uint32_t batch_align;
    uint32_t folder_report_size;
    uint32_t folder_report_align;
} MdLayout;

/* Event callback: see the threading rules above. */
typedef void (MD_CALL *MdEventCallback)(void *ctx, const MdBatch *batch);

/*
 * Folder-scan visitor: called once per file on the caller's thread.
 * relative_path is relative to the scanned root; relative_path and
 * class are borrowed for the call only. Must not recursively scan the
 * same tree.
 */
typedef void (MD_CALL *MdFileClassVisitor)(void *ctx, MdStr relative_path,
                                         const MdFileClass *file_class);

/* ---- Version / layout ---- */
uint32_t MD_CALL md_abi_version(void);
MdStr MD_CALL md_version(void);
/*
 * Newline-separated extensions the router accepts. Owned by the caller
 * (md_str_free); pickers derive their UTType/filter lists from it.
 */
MdStr MD_CALL md_supported_extensions(void);
void MD_CALL md_str_free(MdStr s);
int32_t MD_CALL md_layout(MdLayout *out);

/* ---- Jobs (0 = invalid input) ---- */
uint64_t MD_CALL md_start_conversion(MdStr path);
uint64_t MD_CALL md_start_folder_conversion(MdStr input, MdStr output);
int32_t MD_CALL md_cancel_conversion(uint64_t job_id);
int32_t MD_CALL md_pause_conversion(uint64_t job_id);
int32_t MD_CALL md_resume_conversion(uint64_t job_id);
int32_t MD_CALL md_forget_conversion(uint64_t job_id);

/* ---- Event delivery ---- */
int32_t MD_CALL md_set_event_callback(MdEventCallback cb, void *ctx);
int32_t MD_CALL md_clear_event_callback(void);

/* ---- Settings ---- */
int32_t MD_CALL md_set_speech_engine(MdStr mode);
int32_t MD_CALL md_set_ocr_engine(MdStr mode);
int32_t MD_CALL md_set_parser_engine(MdStr kind, MdStr mode);
int32_t MD_CALL md_set_category_enabled(MdStr category, int32_t enabled);
int32_t MD_CALL md_set_format_enrichment(MdStr format, int32_t enabled);
int32_t MD_CALL md_is_supported(MdStr path);

/*
 * ---- Classification / capabilities ----
 * out->struct_size is honored append-only: set it to the storage you
 * know (0 means "the full struct"). md_scan_folder walks like folder
 * conversion (iterative, symlink-cycle safe, hidden entries skipped)
 * and reports every file through visit.
 */
int32_t MD_CALL md_classify(MdStr path, MdFileClass *out);
int32_t MD_CALL md_capabilities(MdCapabilities *out);
int32_t MD_CALL md_scan_folder(MdStr path, MdFileClassVisitor visit,
                              void *ctx);

/* ---- Synchronous conversions ---- */
int32_t MD_CALL md_convert_sync(MdStr path, MdStr *out, MdStr *err);
int32_t MD_CALL md_convert_bytes(MdStr name, const uint8_t *data, size_t len,
                                MdStr *out, MdStr *err);
int32_t MD_CALL md_reflow(MdStr text, MdStr *out);
int32_t MD_CALL md_convert_folder_sync(MdStr input, MdStr output,
                                      MdFolderReport *report);

/*
 * ---- Host engine registration (typed callbacks) ----
 * See the ownership rules at the top: out fields are host-allocated on
 * success, out_error on failure, and the core releases them exactly
 * once through MdHostFree. Segment text is borrowed for the call.
 * PDF renderers only rasterize (raw PNG bytes in out_png); OCR stays in
 * the core.
 */
typedef void (MD_CALL *MdHostFree)(void *ptr, size_t len);
typedef void (MD_CALL *MdSegmentCallback)(void *seg_ctx, MdStr text,
                                         int32_t is_final);
typedef int32_t (MD_CALL *MdOcrCallback)(MdStr path, void *ctx,
                                        MdStr *out_text, MdStr *out_error);
typedef int32_t (MD_CALL *MdTranscribeCallback)(MdStr path, void *ctx,
                                               MdSegmentCallback segment,
                                               void *seg_ctx,
                                               MdStr *out_text,
                                               MdStr *out_error);
typedef int32_t (MD_CALL *MdPdfRenderCallback)(MdStr path, int32_t page_index,
                                              void *ctx, MdBytes *out_png,
                                              MdStr *out_error);
typedef int32_t (MD_CALL *MdMediaMetadataCallback)(MdStr path, void *ctx,
                                                  MdStr *out_text,
                                                  MdStr *out_error);

int32_t MD_CALL md_register_transcriber(MdTranscribeCallback cb,
                                       MdHostFree free_fn, void *ctx);
int32_t MD_CALL md_register_ocr(MdOcrCallback cb, MdHostFree free_fn,
                               void *ctx);
int32_t MD_CALL md_register_pdf_renderer(MdPdfRenderCallback cb,
                                        MdHostFree free_fn, void *ctx);
int32_t MD_CALL md_register_media_metadata(MdMediaMetadataCallback cb,
                                          MdHostFree free_fn, void *ctx);
int32_t MD_CALL md_unregister_ocr(void);
int32_t MD_CALL md_unregister_transcriber(void);
int32_t MD_CALL md_unregister_pdf_renderer(void);
int32_t MD_CALL md_unregister_media_metadata(void);

/* ---- Convenience accessors (C / Swift) ---- */
static inline int32_t md_event_type(const MdEvent *event) {
    return event->type;
}
static inline int32_t md_event_has_percent(const MdEvent *event) {
    return event->has_percent;
}
static inline float md_event_percent(const MdEvent *event) {
    return event->percent;
}
static inline MdStr md_event_message(const MdEvent *event) {
    return event->message;
}
static inline MdStr md_event_text(const MdEvent *event) {
    return event->text;
}
static inline MdStr md_event_output(const MdEvent *event) {
    return event->output;
}
static inline MdStr md_event_error(const MdEvent *event) {
    return event->error;
}
static inline int32_t md_event_loggable(const MdEvent *event) {
    return event->loggable;
}
static inline int32_t md_event_phase(const MdEvent *event) {
    return event->phase;
}
static inline uint32_t md_event_duration_ms(const MdEvent *event) {
    return event->duration_ms;
}
static inline uint64_t md_batch_job_id(const MdBatch *batch) {
    return batch->job_id;
}
static inline int32_t md_batch_state(const MdBatch *batch) {
    return batch->state;
}
static inline uint32_t md_batch_event_count(const MdBatch *batch) {
    return batch->event_count;
}
static inline const MdEvent *md_batch_events(const MdBatch *batch) {
    return batch->events;
}
static inline MdStr md_batch_output(const MdBatch *batch) {
    return batch->output;
}
static inline int32_t md_batch_phase(const MdBatch *batch) {
    return batch->phase;
}
static inline int32_t md_batch_engine_kind(const MdBatch *batch) {
    return batch->engine_kind;
}
static inline MdStr md_batch_engine_label(const MdBatch *batch) {
    return batch->engine_label;
}
static inline MdStr md_batch_status_detail(const MdBatch *batch) {
    return batch->status_detail;
}
static inline uint32_t md_batch_word_count(const MdBatch *batch) {
    return batch->word_count;
}
static inline int32_t md_batch_is_terminal(const MdBatch *batch) {
    return batch->is_terminal;
}
static inline int32_t md_str_is_empty(MdStr s) {
    return s.len == 0;
}

/* ---- Compile-time invariants shared with the Rust layout tests ---- */
#if defined(__cplusplus)
#  define MD_STATIC_ASSERT(cond, msg) static_assert(cond, msg)
#  define MD_ALIGNOF(type) alignof(type)
#elif defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
#  define MD_STATIC_ASSERT(cond, msg) _Static_assert(cond, msg)
#  define MD_ALIGNOF(type) _Alignof(type)
#else
#  define MD_STATIC_ASSERT(cond, msg)
#  define MD_ALIGNOF(type) sizeof(type)
#endif

MD_STATIC_ASSERT(MD_ABI_VERSION == 1u, "frozen ABI version");
MD_STATIC_ASSERT(MD_OK == 0, "frozen status");
MD_STATIC_ASSERT(MD_EVENT_PROGRESS == 0 && MD_EVENT_OUTPUT_DELTA == 1 &&
                     MD_EVENT_COMPLETED == 2 && MD_EVENT_FAILED == 3 &&
                     MD_EVENT_CANCELLED == 4,
                 "frozen event tags");
MD_STATIC_ASSERT(MD_STATE_QUEUED == 0 && MD_STATE_RUNNING == 1 &&
                     MD_STATE_SUCCEEDED == 2 && MD_STATE_FAILED == 3 &&
                     MD_STATE_CANCELLED == 4,
                 "frozen job states");
MD_STATIC_ASSERT(MD_KIND_TEXT == 0 && MD_KIND_MARKUP == 1 &&
                     MD_KIND_DATA == 2 && MD_KIND_DOCUMENT == 3 &&
                     MD_KIND_SPREADSHEET == 4 && MD_KIND_SLIDES == 5 &&
                     MD_KIND_IMAGE == 6 && MD_KIND_AUDIO == 7 &&
                     MD_KIND_VIDEO == 8 && MD_KIND_ARCHIVE == 9 &&
                     MD_KIND_DATABASE == 10 && MD_KIND_FOLDER == 11 &&
                     MD_KIND_OTHER == 12,
                 "frozen file kinds");
MD_STATIC_ASSERT(MD_CAT_DOCUMENT == 0 && MD_CAT_IMAGE == 1 &&
                     MD_CAT_AUDIO == 2 && MD_CAT_ARCHIVE == 3 &&
                     MD_CAT_TEXT == 4 && MD_CAT_DATA == 5,
                 "frozen categories");
MD_STATIC_ASSERT(MD_ENGINE_NONE == 0 && MD_ENGINE_OCR == 1 &&
                     MD_ENGINE_SPEECH == 2 && MD_ENGINE_CAPTIONS == 3 &&
                     MD_ENGINE_RICH_TEXT == 4 && MD_ENGINE_CONTACTS == 5 &&
                     MD_ENGINE_TEXT == 6 && MD_ENGINE_PDF_TEXT == 7 &&
                     MD_ENGINE_PDF_RENDER == 8 && MD_ENGINE_OTHER == 9,
                 "engine kinds");
MD_STATIC_ASSERT(MD_PHASE_QUEUED == 0 && MD_PHASE_RUNNING == 1 &&
                     MD_PHASE_OCR == 2 && MD_PHASE_SPEECH == 3 &&
                     MD_PHASE_CAPTIONS == 4 && MD_PHASE_REFLOW == 5 &&
                     MD_PHASE_DONE == 6 && MD_PHASE_FAILED == 7 &&
                     MD_PHASE_CANCELLED == 8,
                 "job phases");

MD_STATIC_ASSERT(offsetof(MdStr, ptr) == 0, "MdStr.ptr first");
MD_STATIC_ASSERT(offsetof(MdStr, len) == sizeof(const char *),
                 "MdStr.len follows ptr");
MD_STATIC_ASSERT(sizeof(MdStr) == 2 * sizeof(const char *), "MdStr no padding");

MD_STATIC_ASSERT(offsetof(MdBytes, ptr) == 0, "MdBytes.ptr first");
MD_STATIC_ASSERT(offsetof(MdBytes, len) == sizeof(uint8_t *),
                 "MdBytes.len follows ptr");
MD_STATIC_ASSERT(sizeof(MdBytes) == 2 * sizeof(uint8_t *), "MdBytes no padding");
MD_STATIC_ASSERT(MD_ALIGNOF(MdBytes) == MD_ALIGNOF(MdStr),
                 "MdBytes aligned like MdStr");

MD_STATIC_ASSERT(offsetof(MdEvent, struct_size) == 0, "MdEvent.struct_size");
MD_STATIC_ASSERT(offsetof(MdEvent, type) == 4, "MdEvent.type");
MD_STATIC_ASSERT(offsetof(MdEvent, has_percent) == 8, "MdEvent.has_percent");
MD_STATIC_ASSERT(offsetof(MdEvent, percent) == 12, "MdEvent.percent");
MD_STATIC_ASSERT(offsetof(MdEvent, message) == 16, "MdEvent.message");
MD_STATIC_ASSERT(offsetof(MdEvent, text) ==
                     offsetof(MdEvent, message) + sizeof(MdStr),
                 "MdEvent.text");
MD_STATIC_ASSERT(offsetof(MdEvent, output) ==
                     offsetof(MdEvent, text) + sizeof(MdStr),
                 "MdEvent.output");
MD_STATIC_ASSERT(offsetof(MdEvent, error) ==
                     offsetof(MdEvent, output) + sizeof(MdStr),
                 "MdEvent.error");
MD_STATIC_ASSERT(offsetof(MdEvent, loggable) ==
                     offsetof(MdEvent, error) + sizeof(MdStr),
                 "MdEvent.loggable");
MD_STATIC_ASSERT(offsetof(MdEvent, phase) == offsetof(MdEvent, loggable) + 4,
                 "MdEvent.phase");
MD_STATIC_ASSERT(offsetof(MdEvent, duration_ms) == offsetof(MdEvent, phase) + 4,
                 "MdEvent.duration_ms");
MD_STATIC_ASSERT(sizeof(MdEvent) >= offsetof(MdEvent, duration_ms) + 4,
                 "MdEvent holds duration_ms");
MD_STATIC_ASSERT(sizeof(MdEvent) % MD_ALIGNOF(MdEvent) == 0,
                 "MdEvent size multiple of alignment");
MD_STATIC_ASSERT(MD_ALIGNOF(MdEvent) == MD_ALIGNOF(MdStr),
                 "MdEvent aligned like MdStr");

MD_STATIC_ASSERT(offsetof(MdBatch, struct_size) == 0, "MdBatch.struct_size");
MD_STATIC_ASSERT(offsetof(MdBatch, abi_version) == 4, "MdBatch.abi_version");
MD_STATIC_ASSERT(offsetof(MdBatch, job_id) == 8, "MdBatch.job_id");
MD_STATIC_ASSERT(offsetof(MdBatch, state) == 16, "MdBatch.state");
MD_STATIC_ASSERT(offsetof(MdBatch, event_count) == 20, "MdBatch.event_count");
MD_STATIC_ASSERT(offsetof(MdBatch, events) == 24, "MdBatch.events");
MD_STATIC_ASSERT(offsetof(MdBatch, output) ==
                     offsetof(MdBatch, events) + sizeof(void *),
                 "MdBatch.output");
MD_STATIC_ASSERT(offsetof(MdBatch, phase) ==
                     offsetof(MdBatch, output) + sizeof(MdStr),
                 "MdBatch.phase");
MD_STATIC_ASSERT(offsetof(MdBatch, engine_kind) == offsetof(MdBatch, phase) + 4,
                 "MdBatch.engine_kind");
MD_STATIC_ASSERT(offsetof(MdBatch, engine_label) ==
                     offsetof(MdBatch, engine_kind) + 4,
                 "MdBatch.engine_label");
MD_STATIC_ASSERT(offsetof(MdBatch, status_detail) ==
                     offsetof(MdBatch, engine_label) + sizeof(MdStr),
                 "MdBatch.status_detail");
MD_STATIC_ASSERT(offsetof(MdBatch, word_count) ==
                     offsetof(MdBatch, status_detail) + sizeof(MdStr),
                 "MdBatch.word_count");
MD_STATIC_ASSERT(offsetof(MdBatch, is_terminal) ==
                     offsetof(MdBatch, word_count) + 4,
                 "MdBatch.is_terminal");
MD_STATIC_ASSERT(sizeof(MdBatch) == offsetof(MdBatch, is_terminal) + 4,
                 "MdBatch no tail padding");
MD_STATIC_ASSERT(sizeof(MdBatch) % MD_ALIGNOF(MdBatch) == 0,
                 "MdBatch size multiple of alignment");
MD_STATIC_ASSERT(MD_ALIGNOF(MdBatch) == MD_ALIGNOF(uint64_t),
                 "MdBatch aligned like uint64_t");

/* Exact 64-bit layout shared with the Rust layout tests. */
#if SIZE_MAX == UINT64_MAX
MD_STATIC_ASSERT(offsetof(MdEvent, loggable) == 80, "MdEvent.loggable at 80");
MD_STATIC_ASSERT(offsetof(MdEvent, phase) == 84, "MdEvent.phase at 84");
MD_STATIC_ASSERT(offsetof(MdEvent, duration_ms) == 88, "MdEvent.duration_ms at 88");
MD_STATIC_ASSERT(sizeof(MdEvent) == 96, "MdEvent size 96");
MD_STATIC_ASSERT(offsetof(MdBatch, phase) == 48, "MdBatch.phase at 48");
MD_STATIC_ASSERT(offsetof(MdBatch, engine_kind) == 52, "MdBatch.engine_kind at 52");
MD_STATIC_ASSERT(offsetof(MdBatch, engine_label) == 56, "MdBatch.engine_label at 56");
MD_STATIC_ASSERT(offsetof(MdBatch, status_detail) == 72, "MdBatch.status_detail at 72");
MD_STATIC_ASSERT(offsetof(MdBatch, word_count) == 88, "MdBatch.word_count at 88");
MD_STATIC_ASSERT(offsetof(MdBatch, is_terminal) == 92, "MdBatch.is_terminal at 92");
MD_STATIC_ASSERT(sizeof(MdBatch) == 96, "MdBatch size 96");
#endif

MD_STATIC_ASSERT(offsetof(MdFolderReport, struct_size) == 0,
                 "MdFolderReport.struct_size");
MD_STATIC_ASSERT(offsetof(MdFolderReport, converted) == 4,
                 "MdFolderReport.converted");
MD_STATIC_ASSERT(offsetof(MdFolderReport, failed) == 8,
                 "MdFolderReport.failed");
MD_STATIC_ASSERT(offsetof(MdFolderReport, skipped) == 12,
                 "MdFolderReport.skipped");
MD_STATIC_ASSERT(offsetof(MdFolderReport, summary) == 16,
                 "MdFolderReport.summary");
MD_STATIC_ASSERT(offsetof(MdFolderReport, error) ==
                     offsetof(MdFolderReport, summary) + sizeof(MdStr),
                 "MdFolderReport.error");
MD_STATIC_ASSERT(sizeof(MdFolderReport) >=
                     offsetof(MdFolderReport, error) + sizeof(MdStr),
                 "MdFolderReport holds error");

MD_STATIC_ASSERT(offsetof(MdFileClass, struct_size) == 0,
                 "MdFileClass.struct_size");
MD_STATIC_ASSERT(offsetof(MdFileClass, supported) == 4,
                 "MdFileClass.supported");
MD_STATIC_ASSERT(offsetof(MdFileClass, category) == 8,
                 "MdFileClass.category");
MD_STATIC_ASSERT(offsetof(MdFileClass, kind) == 12, "MdFileClass.kind");
MD_STATIC_ASSERT(offsetof(MdFileClass, checkpointable) == 16,
                 "MdFileClass.checkpointable");
MD_STATIC_ASSERT(offsetof(MdFileClass, plain_text) == 20,
                 "MdFileClass.plain_text");
MD_STATIC_ASSERT(offsetof(MdFileClass, is_image) == 24,
                 "MdFileClass.is_image");
MD_STATIC_ASSERT(offsetof(MdFileClass, is_video) == 28,
                 "MdFileClass.is_video");
MD_STATIC_ASSERT(offsetof(MdFileClass, is_audio) == 32,
                 "MdFileClass.is_audio");
MD_STATIC_ASSERT(offsetof(MdFileClass, is_folder) == 36,
                 "MdFileClass.is_folder");
MD_STATIC_ASSERT(sizeof(MdFileClass) == 40, "MdFileClass no tail padding");

MD_STATIC_ASSERT(offsetof(MdCapabilities, struct_size) == 0,
                 "MdCapabilities.struct_size");
MD_STATIC_ASSERT(offsetof(MdCapabilities, abi_version) == 4,
                 "MdCapabilities.abi_version");
MD_STATIC_ASSERT(offsetof(MdCapabilities, has_ocr) == 8,
                 "MdCapabilities.has_ocr");
MD_STATIC_ASSERT(offsetof(MdCapabilities, has_speech) == 12,
                 "MdCapabilities.has_speech");
MD_STATIC_ASSERT(offsetof(MdCapabilities, has_pdf_renderer) == 16,
                 "MdCapabilities.has_pdf_renderer");
MD_STATIC_ASSERT(offsetof(MdCapabilities, has_media_metadata) == 20,
                 "MdCapabilities.has_media_metadata");
MD_STATIC_ASSERT(offsetof(MdCapabilities, has_ai_reflow) == 24,
                 "MdCapabilities.has_ai_reflow");
MD_STATIC_ASSERT(sizeof(MdCapabilities) == 28,
                 "MdCapabilities no tail padding");

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* MARKDOWNIFY_H */
