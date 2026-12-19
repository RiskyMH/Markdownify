package com.riskymh.markdownify

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.pdf.PdfRenderer
import android.media.MediaMetadataRetriever
import android.os.ParcelFileDescriptor
import android.util.Log
import com.google.android.gms.tasks.Tasks
import com.google.mlkit.genai.common.FeatureStatus
import com.google.mlkit.genai.common.audio.AudioSource
import com.google.mlkit.genai.speechrecognition.SpeechRecognition
import com.google.mlkit.genai.speechrecognition.SpeechRecognizerOptions
import com.google.mlkit.genai.speechrecognition.SpeechRecognizerResponse
import com.google.mlkit.genai.speechrecognition.speechRecognizerOptions
import com.google.mlkit.genai.speechrecognition.speechRecognizerRequest
import com.google.mlkit.vision.barcode.BarcodeScanning
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.common.InputImage
import com.google.mlkit.vision.text.TextRecognition
import com.google.mlkit.vision.text.latin.TextRecognizerOptions
import com.sun.jna.Native
import com.sun.jna.NativeLibrary
import com.sun.jna.Pointer
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import java.io.ByteArrayOutputStream
import java.io.File
import java.util.Locale
import java.util.concurrent.TimeUnit

/**
 * Registers Android's system engines into the Rust core (engines.rs):
 * - OCR: ML Kit Text Recognition (on-device, file-based)
 * - PDF page renderer: PdfRenderer rasterizes one scanned page to raw
 *   PNG bytes (the core owns OCR, caps, caching and duplicate detection)
 * - Speech: ML Kit GenAI Speech Recognition, Basic mode (file-based,
 *   API 31+ devices; beta API)
 *
 * Callbacks run on Rust worker threads; both implementations block
 * synchronously (ML Kit Tasks/Flows bridged with runBlocking/await),
 * which is exactly what the core's synchronous engine contract expects.
 * Results are written into the core's out params as malloc'd (ptr, len)
 * pairs and freed by the core via [hostFreeCallback]. If the native lib
 * is absent (e.g. debug build without the .so), the caller catches the
 * load failure and the core simply runs without host engines (audio then
 * reports unsupported on this device).
 */
object NativeEngines {

    private const val MD_OK = 0
    private const val MD_ERR_CONVERSION = 5

    /** Speech recognition is file-based but must not hang a worker forever. */
    private const val SPEECH_TIMEOUT_MS = 30L * 60 * 1000

    private lateinit var appContext: Context

    private val libc = NativeLibrary.getInstance("c")
    private val mallocFn = libc.getFunction("malloc")
    private val freeFn = libc.getFunction("free")

    // malloc takes size_t: 8 bytes on 64-bit ABIs, 4 on armeabi-v7a/x86.
    // Passing a Kotlin Long everywhere would corrupt the stack on 32-bit.
    private fun malloc(size: Long): Pointer? = runCatching {
        val safe = size.coerceAtLeast(1L)
        val arg: Any = if (Native.SIZE_T_SIZE == 8) safe else safe.toInt()
        mallocFn.invokePointer(arrayOf(arg))
    }.getOrNull()

    /**
     * Copy [bytes] into a malloc'd native buffer and write the (ptr, len)
     * pair into [out] (a core `MdStr*` slot).
     *
     * The buffer must NEVER be a Kotlin String or JVM-managed memory:
     * JNA would allocate its own Memory for it, the core would free that
     * pointer through MdHostFree, and JNA's Cleaner would free it again
     * when the object is collected - a double free that corrupts the
     * native heap (crashes surfaced later inside unrelated libraries
     * such as ML Kit or ART).
     */
    private fun respondStr(out: Pointer?, text: String): Int {
        if (out == null) return MD_OK
        val bytes = text.toByteArray(Charsets.UTF_8)
        val ptr = malloc(bytes.size.toLong()) ?: return MD_ERR_CONVERSION
        if (bytes.isNotEmpty()) ptr.write(0, bytes, 0, bytes.size)
        MdStr(ptr, bytes.size.toLong()).writeTo(out)
        return MD_OK
    }

    /** Same ownership contract as [respondStr], for raw PNG bytes. */
    private fun respondBytes(out: Pointer?, bytes: ByteArray): Int {
        if (out == null) return MD_OK
        val ptr = malloc(bytes.size.toLong()) ?: return MD_ERR_CONVERSION
        if (bytes.isNotEmpty()) ptr.write(0, bytes, 0, bytes.size)
        MdBytes().apply {
            this.ptr = ptr
            this.len = SizeT(bytes.size.toLong())
        }.writeTo(out)
        return MD_OK
    }

    private fun respondError(out: Pointer?, message: String): Int {
        if (out != null) {
            val bytes = message.toByteArray(Charsets.UTF_8)
            val ptr = malloc(bytes.size.toLong())
            if (ptr != null) {
                if (bytes.isNotEmpty()) ptr.write(0, bytes, 0, bytes.size)
                MdStr(ptr, bytes.size.toLong()).writeTo(out)
            }
        }
        return MD_ERR_CONVERSION
    }

    private val hostFreeCallback = object : HostFreeCallback {
        override fun invoke(ptr: Pointer?, len: SizeT) {
            if (ptr == null) return
            // The core owns nothing: it hands back exactly the pointer the
            // callback malloc'd, and frees it once. `len` is informational.
            runCatching { freeFn.invokeVoid(arrayOf<Any>(ptr)) }
        }
    }

    private val ocrCallback = object : OcrCallback {
        override fun invoke(
            path: MdStr,
            ctx: Pointer?,
            outText: Pointer?,
            outError: Pointer?,
        ): Int = runCatching {
            val image = InputImage.fromFilePath(appContext, android.net.Uri.fromFile(File(path.string())))
            val client = TextRecognition.getClient(TextRecognizerOptions.DEFAULT_OPTIONS)
            val result = try {
                Tasks.await(client.process(image), 120, TimeUnit.SECONDS)
            } finally {
                client.close()
            }
            // Structured render: each text block is a paragraph (its lines
            // joined with a space), blocks separated by a blank line.
            // Tables/lists aren't exposed by this API.
            val paragraphs = result.textBlocks.mapNotNull { block ->
                val lines = block.lines.map { it.text.trim() }.filter { it.isNotEmpty() }
                if (lines.isEmpty()) null else lines.joinToString(" ")
            }
            val parts = paragraphs.ifEmpty { listOf(result.text.trim()).filter { it.isNotEmpty() } }
                .toMutableList()

            // Barcodes: appended after the text, Apple render format.
            val barcodeLines = runCatching {
                val scanner = BarcodeScanning.getClient()
                val found = try {
                    Tasks.await(scanner.process(image), 60, TimeUnit.SECONDS)
                } finally {
                    scanner.close()
                }
                found.mapNotNull { barcode ->
                    val raw = barcode.rawValue?.trim().orEmpty()
                    if (raw.isEmpty()) null else "- Barcode (${barcodeFormatName(barcode.format)}): $raw"
                }
            }.getOrDefault(emptyList())
            if (barcodeLines.isNotEmpty()) parts.addAll(barcodeLines)

            val text = parts.joinToString("\n\n").trim()
            if (text.isBlank()) {
                Log.w("NativeEngines", "OCR found no text in ${path.string()}")
                respondError(outError, "ML Kit found no text")
            } else {
                respondStr(outText, "$text\n")
            }
        }.getOrElse { e ->
            Log.e("NativeEngines", "OCR failed", e)
            respondError(outError, "ML Kit OCR failed: ${e.message}")
        }
    }

    // Scanned-PDF-page renderer: rasterize page `page` with PdfRenderer
    // to raw PNG bytes. OCR, DPI caps, caching and duplicate-page
    // detection are the core's job (the OCR callback above is the only
    // OCR entry). Callbacks arrive on Rust worker threads and concurrent
    // jobs may race, so the renderer is opened and closed per call (pages
    // are sequential within a job; the reopen cost is accepted for
    // correctness over a shared instance).
    private val pdfRenderCallback = object : PdfRenderCallback {
        override fun invoke(
            path: MdStr,
            page: Int,
            ctx: Pointer?,
            outPng: Pointer?,
            outError: Pointer?,
        ): Int = runCatching {
            val pfd = ParcelFileDescriptor.open(File(path.string()), ParcelFileDescriptor.MODE_READ_ONLY)
            // PdfRenderer owns the descriptor once constructed (see
            // Inspector.kt): only close it ourselves if construction failed.
            val renderer = try {
                PdfRenderer(pfd)
            } catch (e: Throwable) {
                runCatching { pfd.close() }
                throw e
            }
            try {
                require(page in 0 until renderer.pageCount) {
                    "page index $page out of range (pageCount=${renderer.pageCount})"
                }
                val pdfPage = renderer.openPage(page)
                try {
                    val pageWidth = pdfPage.width.coerceAtLeast(1)
                    val pageHeight = pdfPage.height.coerceAtLeast(1)
                    // Page size is in points; render at ~2x for OCR
                    // legibility, capping the longest side ~2000px
                    // (the core enforces its own hard cap on top).
                    val longest = maxOf(pageWidth, pageHeight).toDouble()
                    val scale = minOf(2.0, 2000.0 / longest)
                    val width = (pageWidth * scale).toInt().coerceAtLeast(1)
                    val height = (pageHeight * scale).toInt().coerceAtLeast(1)
                    val bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
                    try {
                        bitmap.eraseColor(Color.WHITE)
                        pdfPage.render(bitmap, null, null, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY)
                        val png = ByteArrayOutputStream()
                        bitmap.compress(Bitmap.CompressFormat.PNG, 100, png)
                        respondBytes(outPng, png.toByteArray())
                    } finally {
                        bitmap.recycle()
                    }
                } finally {
                    pdfPage.close()
                }
            } finally {
                renderer.close()
            }
        }.getOrElse { e ->
            respondError(outError, "PDF page render failed: ${e.message}")
        }
    }

    // Media metadata (title/artist/album) as the same Markdown section the
    // other frontends produce. MediaMetadataRetriever is the only OS API
    // for this on Android; the core streams it ahead of the transcript
    // when the "media" enrichment is enabled.
    private val mediaMetadataCallback = object : MediaMetadataCallback {
        override fun invoke(
            path: MdStr,
            ctx: Pointer?,
            outText: Pointer?,
            outError: Pointer?,
        ): Int = runCatching {
            val retriever = MediaMetadataRetriever()
            try {
                retriever.setDataSource(path.string())
                val lines = mutableListOf<String>()
                fun push(label: String, key: Int) {
                    val value = retriever.extractMetadata(key)?.trim().orEmpty()
                    if (value.isNotEmpty()) lines.add("- $label: $value")
                }
                push("Title", MediaMetadataRetriever.METADATA_KEY_TITLE)
                push("Artist", MediaMetadataRetriever.METADATA_KEY_ARTIST)
                push("Album", MediaMetadataRetriever.METADATA_KEY_ALBUM)
                if (lines.isEmpty()) {
                    respondError(outError, "No media metadata")
                } else {
                    // Same section shape as Apple/Windows: heading, blank
                    // line, entries, trailing newline.
                    respondStr(outText, "## Media metadata\n\n" + lines.joinToString("\n") + "\n")
                }
            } finally {
                runCatching { retriever.release() }
            }
        }.getOrElse { e ->
            respondError(outError, "Media metadata failed: ${e.message}")
        }
    }

    private fun barcodeFormatName(format: Int): String = when (format) {
        Barcode.FORMAT_QR_CODE -> "QR_CODE"
        Barcode.FORMAT_AZTEC -> "AZTEC"
        Barcode.FORMAT_CODABAR -> "CODABAR"
        Barcode.FORMAT_CODE_39 -> "CODE_39"
        Barcode.FORMAT_CODE_93 -> "CODE_93"
        Barcode.FORMAT_CODE_128 -> "CODE_128"
        Barcode.FORMAT_DATA_MATRIX -> "DATA_MATRIX"
        Barcode.FORMAT_EAN_8 -> "EAN_8"
        Barcode.FORMAT_EAN_13 -> "EAN_13"
        Barcode.FORMAT_ITF -> "ITF"
        Barcode.FORMAT_PDF417 -> "PDF417"
        Barcode.FORMAT_UPC_A -> "UPC_A"
        Barcode.FORMAT_UPC_E -> "UPC_E"
        else -> "unknown"
    }

    private val transcriberCallback = object : TranscriberCallback {
        override fun invoke(
            path: MdStr,
            ctx: Pointer?,
            segmentCallback: SegmentCallback,
            segmentCtx: Pointer?,
            outText: Pointer?,
            outError: Pointer?,
        ): Int = runCatching {
            runBlocking {
                val options = speechRecognizerOptions {
                    locale = Locale.US
                    preferredMode = SpeechRecognizerOptions.Mode.MODE_BASIC
                }
                val recognizer = SpeechRecognition.getClient(options)
                try {
                    withTimeout(SPEECH_TIMEOUT_MS) {
                        when (val status = recognizer.checkStatus()) {
                            FeatureStatus.UNAVAILABLE -> throw IllegalStateException(
                                "ML Kit speech model unavailable on this device " +
                                    "(needs a supported device/locale and Google's speech service)",
                            )
                            FeatureStatus.DOWNLOADABLE ->
                                recognizer.download().collect { /* system-managed model fetch */ }
                            else -> Unit
                        }
                        val collected = StringBuilder()
                        val request = speechRecognizerRequest {
                            audioSource = AudioSource.fromFile(File(path.string()))
                        }
                        recognizer.startRecognition(request).collect { response ->
                            when (response) {
                                is SpeechRecognizerResponse.FinalTextResponse -> {
                                    val t = response.text
                                    if (t.isNotBlank()) {
                                        // Segment text is borrowed for the
                                        // call only; JNA Memory is fine here
                                        // (the core never frees it).
                                        val keepAlive = mutableListOf<Any>()
                                        segmentCallback.invoke(segmentCtx, MdStr.of(t, keepAlive), 1)
                                        collected.append(t).append('\n')
                                    }
                                }
                                is SpeechRecognizerResponse.ErrorResponse -> {
                                    throw IllegalStateException("ML Kit speech error: $response")
                                }
                                // Finals only: partial/interim response types in the
                                // beta API are named inconsistently across releases,
                                // and ONE_SHOT file mode may not vend them at all.
                                // Forwarding interim segments (isFinal=0) is left
                                // out deliberately rather than guessing API names.
                                else -> Unit
                            }
                        }
                        respondStr(outText, collected.toString())
                    }
                } finally {
                    recognizer.close()
                }
            }
        }.getOrElse { e ->
            Log.e("NativeEngines", "Speech transcription failed", e)
            respondError(outError, "ML Kit speech failed: ${e.message}")
        }
    }

    fun register(context: Context) {
        appContext = context.applicationContext
        // Registration returns a typed status code. The callback objects
        // stay alive in this object and in the core; every result buffer is
        // malloc'd and released by the core through hostFreeCallback.
        fun register(name: String, ok: Boolean) {
            // One line per engine: a silent registration failure would
            // otherwise surface only as a capability quietly disappearing
            // from Settings.
            if (ok) Log.i("NativeEngines", "$name engine registered")
            else Log.w("NativeEngines", "$name engine registration failed")
        }
        register("OCR", CoreBridge.registerOcr(ocrCallback, hostFreeCallback))
        register("Speech", CoreBridge.registerTranscriber(transcriberCallback, hostFreeCallback))
        register("PDF renderer", CoreBridge.registerPdfRenderer(pdfRenderCallback, hostFreeCallback))
        register("Media metadata", CoreBridge.registerMediaMetadata(mediaMetadataCallback, hostFreeCallback))
    }
}
