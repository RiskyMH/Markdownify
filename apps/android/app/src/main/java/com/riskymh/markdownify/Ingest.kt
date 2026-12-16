package com.riskymh.markdownify

import android.content.Context
import android.net.Uri
import android.os.StatFs
import android.util.Log
import androidx.documentfile.provider.DocumentFile
import java.io.File
import java.io.InputStream
import java.io.OutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.util.UUID

// ---- Ingest / export helpers ----

/** Cache directory holding one subdirectory per import batch. */
internal const val IMPORT_CACHE_DIR = "md-in"

/** One fresh, unique batch directory under the import cache. */
internal fun newBatchDir(context: Context): File =
    File(File(context.cacheDir, IMPORT_CACHE_DIR), UUID.randomUUID().toString())
        .apply { mkdirs() }

/** Hard cap for URL ingests: a pasted link must not fill the cache. */
private const val MAX_DOWNLOAD_BYTES = 64L * 1024 * 1024

/** Hard cap for one cached import (single file or a whole picked tree). */
private const val MAX_IMPORT_BYTES = 512L * 1024 * 1024

/** Free cache space left untouched so the app can still run. */
private const val CACHE_RESERVE_BYTES = 64L * 1024 * 1024

private class CacheLimitException : Exception("import exceeds the cache limit")

/**
 * Shared byte budget for one import operation: capped both absolutely and
 * by the cache volume's free space, consumed while copying (nothing is
 * materialized first).
 */
private class ImportBudget(context: Context) {
    private val limit: Long = run {
        val free = runCatching { StatFs(context.cacheDir.absolutePath).availableBytes }
            .getOrNull()
        // Unknown free space: fall back to the absolute cap rather than
        // refusing every import.
        if (free == null) MAX_IMPORT_BYTES
        else minOf(MAX_IMPORT_BYTES, (free - CACHE_RESERVE_BYTES).coerceAtLeast(0L))
    }
    private var used = 0L

    fun allow(count: Int): Boolean {
        if (used + count > limit) return false
        used += count
        return true
    }
}

/** Copy [this] into [out], stopping once [budget] is exhausted. */
private fun InputStream.copyInto(out: OutputStream, budget: ImportBudget) {
    val buffer = ByteArray(DEFAULT_BUFFER_SIZE)
    while (true) {
        val read = read(buffer)
        if (read < 0) break
        if (!budget.allow(read)) throw CacheLimitException()
        out.write(buffer, 0, read)
    }
}

private fun sanitizeFileName(raw: String): String {
    val cleaned = raw.substringAfterLast('/').substringAfterLast('\\')
        .replace(Regex("[^A-Za-z0-9._-]"), "_")
    return cleaned.ifBlank { "file" }
}

fun copyUriToCache(context: Context, uri: Uri): File? {
    val batchDir = newBatchDir(context)
    return runCatching {
        val rawName = uri.lastPathSegment?.substringAfterLast('/') ?: "file"
        val dest = File(batchDir, sanitizeFileName(rawName))
        val input = context.contentResolver.openInputStream(uri)
            ?: error("cannot open $uri")
        val budget = ImportBudget(context)
        input.use { src -> dest.outputStream().use { src.copyInto(it, budget) } }
        dest
    }.getOrElse {
        // A failed copy would leave an empty/partial batch dir in the
        // cache forever.
        Log.w("Ingest", "Could not copy $uri: ${it.message}")
        batchDir.deleteRecursively()
        null
    }
}

fun ingestText(context: Context, text: String): File? {
    val trimmed = text.trim()
    if (trimmed.isEmpty()) return null
    val batchDir = newBatchDir(context)
    val isUrl = (trimmed.startsWith("http://") || trimmed.startsWith("https://")) &&
        !trimmed.contains(' ') && !trimmed.contains('\n')
    if (!isUrl) {
        val dest = File(batchDir, "pasted-text.txt")
        dest.writeText(text)
        return dest
    }
    var partial: File? = null
    return runCatching {
        val url = URL(trimmed)
        val conn = (url.openConnection() as HttpURLConnection).apply {
            instanceFollowRedirects = true
            connectTimeout = 15_000
            readTimeout = 30_000
            setRequestProperty("User-Agent", "Mozilla/5.0 (Android) Markdownify")
        }
        try {
            val code = conn.responseCode
            if (code !in 200..299) error("HTTP $code")
            val ext = url.path.substringAfterLast('.', "").lowercase()
                .ifEmpty { "html" }
            val base = url.path.substringAfterLast('/').substringBeforeLast('.')
                .ifBlank { "download" }
            val dest = File(batchDir, sanitizeFileName("$base.$ext"))
            partial = dest
            var total = 0L
            conn.inputStream.use { input ->
                dest.outputStream().use { out ->
                    val buffer = ByteArray(DEFAULT_BUFFER_SIZE)
                    while (true) {
                        val read = input.read(buffer)
                        if (read < 0) break
                        total += read
                        if (total > MAX_DOWNLOAD_BYTES) {
                            error("download exceeds ${MAX_DOWNLOAD_BYTES / (1024 * 1024)} MB")
                        }
                        out.write(buffer, 0, read)
                    }
                }
            }
            dest
        } finally {
            // Release the socket/connection even when the read fails.
            conn.disconnect()
        }
    }.getOrElse {
        partial?.delete()
        val dest = File(batchDir, "download-failed.txt")
        dest.writeText("Could not download $trimmed: ${it.message}")
        dest
    }
}

/**
 * Copy a SAF tree into [destDir]. Returns false when some entry could not
 * be read (or the byte budget ran out) instead of failing silently.
 */
fun copyTree(context: Context, node: DocumentFile?, destDir: File): Boolean {
    if (node == null) return false
    val budget = ImportBudget(context)
    return runCatching {
        destDir.mkdirs()
        copyTreeInto(context, node, destDir, budget)
    }.getOrElse {
        Log.w("Ingest", "Folder copy into $destDir stopped: ${it.message}")
        false
    }
}

private fun copyTreeInto(
    context: Context,
    node: DocumentFile,
    destDir: File,
    budget: ImportBudget,
): Boolean {
    var allOk = true
    for (child in node.listFiles()) {
        val name = child.name ?: "file"
        // Hidden entries are not imported (any path segment, not just files).
        if (name.startsWith(".")) continue
        val dest = uniqueDest(destDir, sanitizeFileName(name))
        if (child.isDirectory) {
            dest.mkdirs()
            if (!copyTreeInto(context, child, dest, budget)) allOk = false
        } else if (child.isFile) {
            val ok = runCatching {
                context.contentResolver.openInputStream(child.uri)?.use { input ->
                    dest.outputStream().use { input.copyInto(it, budget) }
                } ?: error("cannot open ${child.uri}")
                true
            }.getOrElse { e ->
                Log.w("Ingest", "Could not copy ${child.uri}: ${e.message}")
                dest.delete()
                // Out of budget: no later file can succeed either.
                if (e is CacheLimitException) throw e
                false
            }
            if (!ok) allOk = false
        }
    }
    return allOk
}

/** Sanitized names can collide (a/b.txt and a_b.txt): keep both. */
private fun uniqueDest(dir: File, name: String): File {
    var candidate = File(dir, name)
    if (!candidate.exists()) return candidate
    val dot = name.lastIndexOf('.')
    val base = if (dot > 0) name.substring(0, dot) else name
    val ext = if (dot > 0) name.substring(dot) else ""
    var i = 1
    while (candidate.exists()) {
        candidate = File(dir, "$base ($i)$ext")
        i++
    }
    return candidate
}

/**
 * Write each job as <stem>.md into the picked tree, preserving
 * folder-relative paths for folder children (displayName is the
 * relative path). Markdown only — asset bytes never cross the FFI.
 */
fun exportJobsToTree(context: Context, treeUri: Uri, jobs: List<Job>): Boolean {
    val root = DocumentFile.fromTreeUri(context, treeUri) ?: return false
    var allOk = true
    for (job in jobs) {
        val relPath = job.displayName ?: job.name
        val segments = relPath.split('/').filter { it.isNotBlank() && it != "." && it != ".." }
        val fileSegment = segments.lastOrNull() ?: "output"
        val stem = sanitizeFileName(fileSegment.substringBeforeLast('.')).ifEmpty { "output" }
        var dir: DocumentFile = root
        var dirsOk = true
        for (segment in segments.dropLast(1)) {
            val safe = sanitizeFileName(segment)
            val existing = dir.findFile(safe)
            dir = if (existing != null && existing.isDirectory) existing
                else dir.createDirectory(safe) ?: run { dirsOk = false; dir }
        }
        if (!dirsOk) {
            allOk = false
            continue
        }
        val md = dir.createFile("text/markdown", "$stem.md")
        val mdOk = md != null && runCatching {
            context.contentResolver.openOutputStream(md.uri)?.use {
                it.write(job.output.toByteArray(Charsets.UTF_8))
            } ?: error("no stream")
            true
        }.getOrDefault(false)
        if (!mdOk) {
            // Don't leave an empty document behind on a failed write.
            runCatching { md?.delete() }
            Log.w("Ingest", "Could not export ${job.name}")
            allOk = false
        }
    }
    return allOk
}
