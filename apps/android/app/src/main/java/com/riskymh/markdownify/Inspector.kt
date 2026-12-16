package com.riskymh.markdownify

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.pdf.PdfRenderer
import android.media.MediaPlayer
import android.os.ParcelFileDescriptor
import android.util.Log
import android.widget.VideoView
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.isActive
import kotlinx.coroutines.withContext
import java.io.File

@Composable
fun InspectorPane(
    store: JobStore,
    onOpenExternal: (Job) -> Unit,
    modifier: Modifier = Modifier,
) {
    val selectedJobs = store.selectedJobs
    Column(
        // Surface ladder: inspector pane at surfaceContainerLow, cards
        // at surfaceContainer.
        modifier.background(MaterialTheme.colorScheme.surfaceContainerLow)
            .verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = androidx.compose.foundation.layout.Arrangement.spacedBy(16.dp),
    ) {
        if (selectedJobs.size > 1) {
            InspectorCard("Selection") {
                Text(
                    "Copy and Share act on the whole selection.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
                )
                MetaRow("Files", "${selectedJobs.size}")
                CardDivider()
                MetaRow("Total size", formatSize(selectedJobs.sumOf { it.sizeBytes }))
                CardDivider()
                MetaRow("Words", "${selectedJobs.sumOf { it.wordCount }}")
                CardDivider()
                MetaRow("Characters", "${selectedJobs.sumOf { it.output.length }}")
            }
        } else if (selectedJobs.size == 1) {
            val job = selectedJobs.first()
            Card(
                shape = MaterialTheme.shapes.large,
                colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
                elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(Modifier.padding(16.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        JobIcon(job, Modifier.size(40.dp).clickable { onOpenExternal(job) })
                        Column(Modifier.weight(1f).padding(start = 12.dp)) {
                            Text(
                                job.name,
                                style = MaterialTheme.typography.titleMedium,
                                maxLines = 2,
                                overflow = androidx.compose.ui.text.style.TextOverflow.Ellipsis,
                                modifier = Modifier.clickable { onOpenExternal(job) },
                            )
                            Text(
                                if (job.sizeString.isEmpty()) job.kindLabel
                                else "${job.kindLabel} \u00b7 ${job.sizeString}",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                    SourcePreview(job, Modifier.padding(top = 12.dp))
                }
            }
            InspectorCard("Metadata") {
                MetaRow("Kind", job.kindLabel)
                CardDivider()
                MetaRow("Format", job.fileExtension.uppercase().ifEmpty { "\u2014" })
                val engineLabel = job.engineLabel?.takeIf { it.isNotEmpty() }
                if (engineLabel != null) {
                    // The core only knows a host engine ran; name the Android
                    // framework behind it (ML Kit for text, PdfRenderer for
                    // PDF page rasterizing).
                    val shown = when {
                        !engineLabel.equals("host engine", ignoreCase = true) -> engineLabel
                        job.engineKind == CoreBatch.ENGINE_PDF_RENDER -> "PdfRenderer"
                        else -> "ML Kit"
                    }
                    val engineKind = CoreBatch.engineKindLabel(job.engineKind)
                    CardDivider()
                    MetaRow(
                        "Engine",
                        listOfNotNull(engineKind.ifEmpty { null }, shown).joinToString(" \u00b7 "),
                    )
                }
                CardDivider()
                MetaRow("Characters", "${job.output.length}")
                CardDivider()
                MetaRow("Words", "${job.wordCount}")
                CardDivider()
                MetaRow("Size", job.sizeString.ifEmpty { "\u2014" })
            }
            if (job.log.isNotEmpty()) {
                InspectorCard("Activity") {
                    Column(
                        Modifier.heightIn(max = 260.dp).verticalScroll(rememberScrollState())
                            .padding(horizontal = 16.dp, vertical = 8.dp),
                    ) {
                        for (line in job.log) {
                            Text(
                                line,
                                style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
            }
        } else {
            EmptyState(
                title = "No file selected",
                description = "Select a file to see its details.",
                icon = Icons.Outlined.Info,
            )
        }
    }
}

@Composable
private fun InspectorCard(title: String, content: @Composable () -> Unit) {
    // Same language as Settings: header above the grouped card.
    Column(Modifier.fillMaxWidth()) {
        Text(
            title.uppercase(),
            style = MaterialTheme.typography.titleSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(start = 4.dp, end = 4.dp, bottom = 8.dp),
        )
        Card(
            shape = MaterialTheme.shapes.large,
            colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
            elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(Modifier.fillMaxWidth().padding(bottom = 8.dp)) {
                content()
            }
        }
    }
}

@Composable
private fun CardDivider() {
    HorizontalDivider(
        color = MaterialTheme.colorScheme.outlineVariant,
        modifier = Modifier.padding(horizontal = 16.dp),
    )
}

@Composable
private fun MetaRow(label: String, value: String) {
    // Proportional label/value split: a fixed label width squeezed long
    // values (engine names, statuses) in the wide 320dp pane.
    Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp)) {
        Text(
            label,
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 1,
            overflow = androidx.compose.ui.text.style.TextOverflow.Ellipsis,
            modifier = Modifier.weight(0.42f),
        )
        Text(
            value,
            style = MaterialTheme.typography.bodyMedium,
            textAlign = androidx.compose.ui.text.style.TextAlign.End,
            maxLines = 2,
            overflow = androidx.compose.ui.text.style.TextOverflow.Ellipsis,
            modifier = Modifier.weight(0.58f),
        )
    }
}

/** Source preview per kind; every path is guarded and hides on failure. */
@Composable
private fun SourcePreview(job: Job, modifier: Modifier = Modifier) {
    val file = remember(job.sourcePath) { File(job.sourcePath) }
    when {
        job.isFolder || !file.exists() -> Unit
        job.isImage -> ImagePreview(file, modifier)
        job.isPDF -> PdfPreview(file, modifier)
        job.isVideo -> VideoPreview(file, modifier)
        job.isAudio -> AudioPreview(file, modifier)
        // Nothing embeddable: the header row already shows this job's icon,
        // so repeating it here is just a second placeholder.
        else -> Unit
    }
}

@Composable
private fun ImagePreview(file: File, modifier: Modifier = Modifier) {
    val bitmap by produceState<Bitmap?>(null, file.absolutePath) {
        value = withContext(Dispatchers.IO) { decodeSampled(file, 1024) }
    }
    bitmap?.let { bmp ->
        Image(
            bitmap = bmp.asImageBitmap(),
            contentDescription = "Source image preview: ${file.name}",
            modifier = modifier.fillMaxWidth().heightIn(max = 320.dp),
            contentScale = ContentScale.Fit,
        )
    }
}

private fun decodeSampled(file: File, maxPixel: Int): Bitmap? {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeFile(file.absolutePath, bounds)
    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
    var sample = 1
    var w = bounds.outWidth
    var h = bounds.outHeight
    while (maxOf(w, h) > maxPixel && sample < 64) {
        w /= 2; h /= 2; sample *= 2
    }
    val opts = BitmapFactory.Options().apply { inSampleSize = sample }
    return runCatching { BitmapFactory.decodeFile(file.absolutePath, opts) }.getOrNull()
}

@Composable
private fun PdfPreview(file: File, modifier: Modifier = Modifier) {
    val bitmap by produceState<Bitmap?>(null, file.absolutePath) {
        value = withContext(Dispatchers.IO) { renderFirstPdfPage(file) }
    }
    bitmap?.let { bmp ->
        Image(
            bmp.asImageBitmap(),
            contentDescription = "PDF first page preview: ${file.name}",
            modifier = modifier.fillMaxWidth().heightIn(max = 320.dp),
            contentScale = ContentScale.Fit,
        )
    }
}

private fun renderFirstPdfPage(file: File): Bitmap? {
    var pfd: ParcelFileDescriptor? = null
    var renderer: PdfRenderer? = null
    return runCatching {
        val descriptor = ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
        pfd = descriptor
        val pdfRenderer = PdfRenderer(descriptor)
        renderer = pdfRenderer
        val page = pdfRenderer.openPage(0)
        try {
            val pageWidth = page.width.coerceAtLeast(1)
            val pageHeight = page.height.coerceAtLeast(1)
            // Readable 1024px width for normal pages, but cap the LONGEST
            // side: height derived from the aspect alone allocates tens of
            // MB for a poster-sized page (same 2000px cap as NativeEngines).
            val scale = minOf(
                1024.0 / pageWidth,
                MAX_PREVIEW_SIDE / maxOf(pageWidth, pageHeight).toDouble(),
            )
            val width = (pageWidth * scale).toInt().coerceAtLeast(1)
            val height = (pageHeight * scale).toInt().coerceAtLeast(1)
            val bmp = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
            bmp.eraseColor(Color.WHITE)
            page.render(bmp, null, null, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY)
            bmp
        } finally {
            // A render failure must not leak the page.
            runCatching { page.close() }
        }
    }.getOrNull().also {
        runCatching { renderer?.close() }
        // PdfRenderer owns the descriptor once constructed; closing it
        // again here would double close. Only close it if construction
        // failed.
        if (renderer == null) runCatching { pfd?.close() }
    }
}

/** Longest rendered side of a PDF preview bitmap. */
private const val MAX_PREVIEW_SIDE = 2000.0

@Composable
private fun VideoPreview(file: File, modifier: Modifier = Modifier) {
    var failed by remember(file.absolutePath) { mutableStateOf(false) }
    if (failed) return
    // Keyed by path: selecting another video must rebuild the AndroidView
    // instead of reusing the previous file's VideoView.
    key(file.absolutePath) {
        AndroidView(
            factory = { ctx ->
                VideoView(ctx).apply {
                    runCatching {
                        setVideoPath(file.absolutePath)
                        val controller = android.widget.MediaController(ctx)
                        controller.setAnchorView(this)
                        setMediaController(controller)
                        setOnErrorListener { _, _, _ -> failed = true; true }
                    }.onFailure { Log.w("Markdownify", "Video preview failed for ${file.name}", it) }
                }
            },
            modifier = modifier.fillMaxWidth().height(200.dp),
            // VideoView owns a MediaPlayer: stopping it on dispose releases
            // the player/decoder instead of leaking it.
            onRelease = { view -> runCatching { view.stopPlayback() } },
        )
    }
}

@Composable
private fun AudioPreview(file: File, modifier: Modifier = Modifier) {
    var isPlaying by remember(file.absolutePath) { mutableStateOf(false) }
    var player by remember(file.absolutePath) { mutableStateOf<MediaPlayer?>(null) }
    // prepare() is blocking (disk + codec setup), so it runs on IO, never
    // on the main thread.
    LaunchedEffect(file.absolutePath) {
        player = withContext(Dispatchers.IO) {
            val prepared = runCatching {
                MediaPlayer().apply {
                    setDataSource(file.absolutePath)
                    prepare()
                }
            }.getOrNull()
            // Disposed while prepare() is blocking: the assignment below
            // would be discarded with the cancelled coroutine, so release
            // the player here instead of leaking it.
            if (prepared != null && !isActive) {
                runCatching { prepared.release() }
                null
            } else {
                prepared
            }
        }
    }
    // Completion is not otherwise observed: without this the button would
    // stay on "Pause" after the file ended. Rewind so the next tap replays
    // from the start.
    LaunchedEffect(player) {
        player?.setOnCompletionListener { mp ->
            isPlaying = false
            runCatching { mp.seekTo(0) }
        }
    }
    DisposableEffect(file.absolutePath) {
        onDispose {
            runCatching { player?.release() }
            player = null
        }
    }
    val mp = player ?: return
    Row(modifier, verticalAlignment = Alignment.CenterVertically) {
        IconButton(onClick = {
            runCatching {
                if (mp.isPlaying) {
                    mp.pause(); isPlaying = false
                } else {
                    mp.start(); isPlaying = true
                }
            }
        }) {
            Icon(
                if (isPlaying) Icons.Filled.Pause else Icons.Filled.PlayArrow,
                contentDescription = if (isPlaying) "Pause audio" else "Play audio",
            )
        }
        Text(
            if (isPlaying) "Playing ${file.name}" else "Play ${file.name}",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}
