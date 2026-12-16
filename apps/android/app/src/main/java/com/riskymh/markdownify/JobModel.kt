package com.riskymh.markdownify

import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Archive
import androidx.compose.material.icons.filled.Audiotrack
import androidx.compose.material.icons.filled.Code
import androidx.compose.material.icons.filled.Description
import androidx.compose.material.icons.filled.Folder
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.Language
import androidx.compose.material.icons.automirrored.filled.InsertDriveFile
import androidx.compose.material.icons.filled.Movie
import androidx.compose.material.icons.filled.PictureAsPdf
import androidx.compose.material.icons.filled.Slideshow
import androidx.compose.material.icons.filled.Storage
import androidx.compose.material.icons.filled.TableChart
import androidx.compose.material.icons.filled.TextSnippet
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.vector.ImageVector
import java.io.File
import java.util.UUID

private val SIZE_UNITS = arrayOf("B", "KB", "MB", "GB")

fun formatSize(bytes: Long): String {
    if (bytes <= 0L) return ""
    var value = bytes.toDouble()
    var unit = 0
    while (value >= 1024.0 && unit < SIZE_UNITS.lastIndex) { value /= 1024.0; unit++ }
    return if (unit == 0) "$bytes B" else String.format("%.1f %s", value, SIZE_UNITS[unit])
}

private fun computeSizeBytes(file: File): Long = runCatching {
    when {
        !file.exists() -> 0L
        file.isFile -> file.length()
        else -> file.walkTopDown().filter { it.isFile }.sumOf { it.length() }
    }
}.getOrDefault(0L)

/**
 * One conversion. Observable fields are Compose state so the plain
 * (non-ViewModel) JobStore can drive recomposition by mutating jobs in
 * place on the main thread.
 */
@Stable
class Job(
    val sourcePath: String,
    displayName: String? = null,
    parentId: UUID? = null,
    isFolder: Boolean = false,
    reflowed: Boolean = false,
    pendingStart: Boolean = false,
    status: String = "Ready",
    isRunning: Boolean = false,
    isSkipped: Boolean = false,
    // Precomputed on a worker thread by callers that already classified /
    // stat'd the file (folder import): the constructor would otherwise
    // redo both, on whichever thread builds the Job.
    preclassified: FileClass? = null,
    precomputedSize: Long? = null,
) {
    val id: UUID = UUID.randomUUID()
    var displayName: String? by mutableStateOf(displayName)
    var parentId: UUID? by mutableStateOf(parentId)
    var isFolder: Boolean by mutableStateOf(isFolder)

    var coreJobId: Long? by mutableStateOf(null)
    var output: String by mutableStateOf("")
    var rawOutput: String by mutableStateOf("")

    /**
     * Live output accumulator (main thread only). Deltas append here in
     * amortized O(1); [rawOutput] is the published snapshot the UI reads,
     * refreshed on the preview cadence and at terminal. Concatenating into
     * the observable String per delta copied the whole output every time
     * (O(n^2) over a conversion).
     */
    private val rawOutputBuffer = StringBuilder()

    fun appendRawDelta(text: String) {
        rawOutputBuffer.append(text)
    }

    fun clearRawDelta() {
        rawOutputBuffer.setLength(0)
    }

    /** Publish the accumulated text as the observable snapshot. */
    fun publishRawDelta() {
        rawOutput = rawOutputBuffer.toString()
    }

    /** Replace buffer and snapshot with an authoritative value. */
    fun replaceRawOutput(value: String) {
        rawOutputBuffer.setLength(0)
        rawOutputBuffer.append(value)
        rawOutput = value
    }
    var reflowed: Boolean by mutableStateOf(reflowed)
    var status: String by mutableStateOf(status)
    var percent: Float? by mutableStateOf(null)
    var isError: Boolean by mutableStateOf(false)
    var isRunning: Boolean by mutableStateOf(isRunning)
    var isPaused: Boolean by mutableStateOf(false)
    var pendingStart: Boolean by mutableStateOf(pendingStart)
    var resumeClearOnDelta: Boolean by mutableStateOf(false)
    var log: List<String> by mutableStateOf(emptyList())
    /** Monotonic start mark for Activity-log elapsed suffixes. */
    var startedAt: Long? by mutableStateOf(null)
    var wordCount: Int by mutableIntStateOf(0)
    /** MdJobPhase of the latest batch; [CoreBatch.PHASE_UNKNOWN] until one arrives. */
    var phase: Int by mutableIntStateOf(CoreBatch.PHASE_UNKNOWN)
    /** MdEngineKind of the winning engine. */
    var engineKind: Int by mutableIntStateOf(CoreBatch.ENGINE_NONE)
    /** Human-readable engine name from the core (Inspector). */
    var engineLabel: String? by mutableStateOf(null)
    /** Latest status/progress detail from the core. */
    var statusDetail: String by mutableStateOf("")
    /** Unsupported folder entry: not converted, not failed. */
    var isSkipped: Boolean by mutableStateOf(isSkipped)

    // Stat'd once at creation and cached: rows render sizeString on every
    // recomposition. Folder jobs skip the recursive walk: their size is
    // never shown, and walking a whole picked tree here would run on the
    // main thread when the folder row is created (the per-file walk and
    // classification in JobStore.convertFolder already run on IO).
    val sizeBytes: Long = if (isFolder) 0L else precomputedSize ?: computeSizeBytes(File(sourcePath))
    val sizeString: String = formatSize(sizeBytes)

    val name: String get() = displayName ?: File(sourcePath).name
    val fileExtension: String get() = File(sourcePath).extension.lowercase()

    /**
     * Classification from the core, read once at creation (the source path
     * never changes for a job). Null when the core is unavailable.
     */
    val fileClass: FileClass? = preclassified ?: CoreBridge.classify(sourcePath)

    // UI-only override: the core has no PDF flag, and only a real PDF gets
    // the PDF icon and the PDF preview.
    val isPDF: Boolean get() = fileExtension == "pdf"

    val isCheckpointable: Boolean get() = fileClass?.checkpointable == true
    val isPlainTextSource: Boolean get() = fileClass?.plainText == true
    val isImage: Boolean get() = fileClass?.isImage == true
    val isVideo: Boolean get() = fileClass?.isVideo == true
    val isAudio: Boolean get() = fileClass?.isAudio == true

    private val kind: Int get() = fileClass?.kind ?: FileClass.KIND_OTHER

    val kindLabel: String
        get() = if (isFolder) "Folder" else when (kind) {
            FileClass.KIND_TEXT -> "Text"
            FileClass.KIND_MARKUP -> "Markup"
            FileClass.KIND_DATA -> "Data"
            FileClass.KIND_DOCUMENT -> "Document"
            FileClass.KIND_SPREADSHEET -> "Spreadsheet"
            FileClass.KIND_SLIDES -> "Slides"
            FileClass.KIND_IMAGE -> "Image"
            FileClass.KIND_AUDIO -> "Audio"
            FileClass.KIND_VIDEO -> "Video"
            FileClass.KIND_ARCHIVE -> "Archive"
            FileClass.KIND_DATABASE -> "Database"
            FileClass.KIND_FOLDER -> "Folder"
            else -> "Other"
        }

    /**
     * Live status line for list rows and the detail subtitle. Only text the
     * user can act on or watch stays: queued, the running phase (+ percent),
     * paused/stopped, a failure reason, or the skipped marker. Finished and
     * cancelled jobs show nothing (their counts live in the inspector).
     * Folder rows are summarized by the list itself; this returns their
     * aggregate status.
     */
    val subtitle: String
        get() {
            // Folders only carry live aggregate text; their count is a
            // trailing badge and a finished folder's terminal summary
            // ("Done · N converted…") is never shown as a subtitle.
            if (isFolder) return when {
                isRunning -> status
                isPaused -> "Paused"
                else -> ""
            }
            if (isError) return statusDetail.ifEmpty { status }
            if (isSkipped) return "Skipped - unsupported type"
            if (isPaused) return if (isCheckpointable) "Paused" else "Stopped"
            if (isRunning) {
                val phase = CoreBatch.phaseLabel(phase)
                val pct = percent
                return when {
                    phase.isEmpty() -> status
                    pct != null -> "$phase ${pct.toInt()}%"
                    else -> phase
                }
            }
            if (pendingStart) return "Queued"
            return ""
        }

    val icon: ImageVector
        get() = when {
            isFolder -> Icons.Filled.Folder
            isImage -> Icons.Filled.Image
            isAudio -> Icons.Filled.Audiotrack
            isVideo -> Icons.Filled.Movie
            kind == FileClass.KIND_SPREADSHEET -> Icons.Filled.TableChart
            kind == FileClass.KIND_ARCHIVE -> Icons.Filled.Archive
            kind == FileClass.KIND_DATABASE -> Icons.Filled.Storage
            kind == FileClass.KIND_SLIDES -> Icons.Filled.Slideshow
            kind == FileClass.KIND_DOCUMENT ->
                if (isPDF) Icons.Filled.PictureAsPdf else Icons.Filled.Description
            kind == FileClass.KIND_MARKUP -> Icons.Filled.Language
            kind == FileClass.KIND_DATA -> Icons.Filled.Code
            kind == FileClass.KIND_TEXT -> Icons.Filled.TextSnippet
            else -> Icons.AutoMirrored.Filled.InsertDriveFile
        }
}
