package com.riskymh.markdownify

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.sp

/**
 * Read-only Markdown preview: headings sized/bold with dimmed `#`,
 * bold/italic/code/link spans, fences monospace. Markers stay visible —
 * this previews raw Markdown. Highlighting caps at 30k chars; the tail
 * renders plain monospace.
 */
object MarkdownHighlight {
    const val HIGHLIGHT_CHAR_CAP = 30_000

    private enum class Kind { PLAIN, MARKER, CODE, BOLD, ITALIC, LINK_TEXT, FENCE }

    private data class Token(val start: Int, val end: Int, val kind: Kind)

    private val codeRegex = Regex("`([^`]+)`")
    private val boldRegex = Regex("\\*\\*([^*]+)\\*\\*")
    private val italicRegex = Regex("(?<!\\*)\\*([^\\*\\n]+)\\*(?!\\*)")
    private val linkRegex = Regex("\\[([^\\]]+)\\]\\(([^)]+)\\)")
    /** Heading font sizes for levels 1..6, in sp. */
    private val headingSizes = intArrayOf(20, 17, 15, 14, 13, 13)

    fun highlight(
        markdown: String,
        primary: Color,
        secondary: Color,
        link: Color,
        codeBackground: Color,
    ): AnnotatedString {
        if (markdown.length > HIGHLIGHT_CHAR_CAP) {
            val allLines = markdown.split("\n")
            var headCount = 0
            val headLines = mutableListOf<String>()
            var idx = 0
            for (line in allLines) {
                if (headCount + line.length > HIGHLIGHT_CHAR_CAP) break
                headLines.add(line)
                headCount += line.length + 1
                idx++
            }
            val head = highlightLines(headLines.joinToString("\n"), primary, secondary, link, codeBackground)
            val tailText = allLines.subList(idx, allLines.size).joinToString("\n")
            return buildAnnotatedString {
                append(head)
                if (tailText.isNotEmpty()) {
                    withStyle(SpanStyle(color = primary, fontFamily = FontFamily.Monospace)) {
                        if (head.isNotEmpty()) append("\n")
                        append(tailText)
                    }
                }
            }
        }
        return highlightLines(markdown, primary, secondary, link, codeBackground)
    }

    private fun styleFor(kind: Kind, primary: Color, secondary: Color, link: Color, codeBg: Color): SpanStyle =
        when (kind) {
            Kind.PLAIN -> SpanStyle(color = primary)
            Kind.MARKER, Kind.FENCE -> SpanStyle(color = secondary, fontFamily = FontFamily.Monospace)
            Kind.CODE -> SpanStyle(
                color = primary, fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.SemiBold, background = codeBg,
            )
            Kind.BOLD -> SpanStyle(color = primary, fontWeight = FontWeight.Bold)
            Kind.ITALIC -> SpanStyle(color = primary, fontStyle = FontStyle.Italic)
            Kind.LINK_TEXT -> SpanStyle(color = link, textDecoration = TextDecoration.Underline)
        }

    private fun highlightLines(
        markdown: String,
        primary: Color,
        secondary: Color,
        link: Color,
        codeBg: Color,
    ): AnnotatedString {
        val lines = markdown.split("\n")
        return buildAnnotatedString {
            var inFence = false
            lines.forEachIndexed { index, line ->
                if (line.trimStart().startsWith("```")) {
                    inFence = !inFence
                    withStyle(styleFor(Kind.FENCE, primary, secondary, link, codeBg)) { append(line) }
                } else if (inFence) {
                    withStyle(styleFor(Kind.FENCE, primary, secondary, link, codeBg)) { append(line) }
                } else {
                    appendStyledLine(line, primary, secondary, link, codeBg)
                }
                if (index < lines.lastIndex) append("\n")
            }
        }
    }

    private fun AnnotatedString.Builder.appendStyledLine(
        line: String,
        primary: Color,
        secondary: Color,
        link: Color,
        codeBg: Color,
    ) {
        // Headings: whole line bold/sized, `#` markers dimmed.
        val leading = line.takeWhile { it == ' ' }.length
        val trimmed = line.drop(leading)
        val hashes = trimmed.takeWhile { it == '#' }.length
        if (hashes in 1..6 && trimmed.drop(hashes).firstOrNull() == ' ') {
            val size = headingSizes[hashes - 1].sp
            val markerEnd = leading + hashes
            withStyle(SpanStyle(color = secondary, fontWeight = FontWeight.Bold, fontSize = size)) {
                append(line.substring(0, markerEnd))
            }
            withStyle(SpanStyle(color = primary, fontWeight = FontWeight.Bold, fontSize = size)) {
                append(line.substring(markerEnd))
            }
            return
        }

        val tokens = mutableListOf<Token>()
        val claimed = mutableListOf<IntRange>()
        fun overlaps(r: IntRange): Boolean =
            claimed.any { r.first < it.last + 1 && it.first < r.last + 1 }

        fun collect(regex: Regex, kind: Kind) {
            for (match in regex.findAll(line)) {
                val whole = match.range
                val inner = match.groups[1]?.range ?: continue
                if (overlaps(whole)) continue
                claimed.add(whole)
                if (whole.first < inner.first) tokens.add(Token(whole.first, inner.first, Kind.MARKER))
                if (inner.last + 1 < whole.last + 1) tokens.add(Token(inner.last + 1, whole.last + 1, Kind.MARKER))
                tokens.add(Token(inner.first, inner.last + 1, kind))
            }
        }
        // Priority: code > link > bold > italic.
        collect(codeRegex, Kind.CODE)
        collect(linkRegex, Kind.LINK_TEXT)
        collect(boldRegex, Kind.BOLD)
        collect(italicRegex, Kind.ITALIC)

        tokens.sortBy { it.start }
        var pos = 0
        for (token in tokens) {
            if (pos < token.start) {
                withStyle(styleFor(Kind.PLAIN, primary, secondary, link, codeBg)) {
                    append(line.substring(pos, token.start))
                }
            }
            withStyle(styleFor(token.kind, primary, secondary, link, codeBg)) {
                append(line.substring(token.start, token.end))
            }
            pos = token.end
        }
        if (pos < line.length) {
            withStyle(styleFor(Kind.PLAIN, primary, secondary, link, codeBg)) {
                append(line.substring(pos))
            }
        }
    }
}

/**
 * Streaming text past this many chars takes the block path: the document is
 * kept as stable line blocks (each its own Text) and only the growing tail
 * block is re-laid out per sync. Below it the whole string is cheap enough
 * that the simple single-Text path stays.
 */
private const val STREAMING_BLOCK_THRESHOLD = 8_000

/** Lines per stable block: bounds the tail Text's relayout work. */
private const val STREAMING_BLOCK_LINES = 100

/** Above this length the preview switches to plain text (no highlighting). */
private const val PLAIN_PREVIEW_THRESHOLD = 60_000

/**
 * Incremental line-block cache for the streaming path (main thread only).
 * Feeds only the appended suffix through the line splitter and keeps every
 * completed block as an immutable String, so unchanged blocks keep their
 * remembered measurement across 250 ms syncs instead of re-splitting and
 * re-laying out the whole AnnotatedString.
 *
 * A fully virtualized preview (LazyColumn of lines) is out of scope: the
 * preview lives inside DetailPane's verticalScroll (nested lazy scrolling is
 * not allowed) and SelectionContainer/table horizontal scroll would have to
 * be re-implemented per line.
 */
private class StreamingBlocks {
    private val blocks = mutableListOf<String>()
    private val current = StringBuilder()
    private val tail = StringBuilder()
    private var currentLines = 0
    private var lastText = ""

    fun update(text: String): List<String> {
        if (text == lastText) return snapshot()
        // Append-only is the normal streaming case; a resume-clear or any
        // rewrite falls back to rebuilding from scratch.
        if (!text.startsWith(lastText)) reset()
        tail.append(text, lastText.length, text.length)
        lastText = text
        var newline = tail.indexOf("\n")
        while (newline >= 0) {
            current.append(tail, 0, newline + 1)
            tail.delete(0, newline + 1)
            if (++currentLines >= STREAMING_BLOCK_LINES) flush()
            newline = tail.indexOf("\n")
        }
        return snapshot()
    }

    private fun reset() {
        blocks.clear()
        current.setLength(0)
        tail.setLength(0)
        currentLines = 0
        lastText = ""
    }

    private fun flush() {
        // Drop the trailing newline: Column stacks the blocks, so the
        // separator would otherwise render as an extra blank line.
        blocks.add(current.toString().removeSuffix("\n"))
        current.setLength(0)
        currentLines = 0
    }

    private fun snapshot(): List<String> {
        if (current.isEmpty() && tail.isEmpty()) return blocks
        val last = buildString(current.length + tail.length) {
            append(current)
            append(tail)
        }.removeSuffix("\n")
        val out = ArrayList<String>(blocks.size + 1)
        out.addAll(blocks)
        if (last.isNotEmpty()) out.add(last)
        return out
    }
}

@Composable
private fun StreamingPlainText(text: String, style: TextStyle) {
    val blocks = remember { StreamingBlocks() }.update(text)
    for (block in blocks) {
        Text(text = block, style = style)
    }
}

/**
 * Read-only preview text: plain selectable while streaming, for
 * plain-text sources, or over 60k chars; highlighted otherwise.
 * Caller supplies scrolling.
 */
@Composable
fun MarkdownPreview(
    text: String,
    isPlainTextSource: Boolean,
    isStreaming: Boolean,
    modifier: Modifier = Modifier,
) {
    val scheme = MaterialTheme.colorScheme
    val usePlain = isPlainTextSource || isStreaming || text.length > PLAIN_PREVIEW_THRESHOLD
    // Preview type: 14sp mono / 20sp line height in the DetailPane 16dp
    // inset (~40 chars/line at this width); larger sizes read too big at
    // this measure. Headings in MarkdownHighlight scale proportionally
    // from the same base.
    val style = MaterialTheme.typography.bodyLarge.copy(
        fontFamily = FontFamily.Monospace,
        fontSize = 14.sp,
        lineHeight = 20.sp,
    )
    // Streaming is already plain (no highlighting), but re-splitting and
    // re-laying out the whole document per sync is wasted work. Past the
    // threshold keep stable blocks and only update the tail; tables lose
    // their per-line horizontal scroll while streaming (they regain it at
    // terminal).
    if (isStreaming && text.length > STREAMING_BLOCK_THRESHOLD) {
        SelectionContainer(modifier = modifier) {
            Column(Modifier.semantics { contentDescription = "Markdown preview" }) {
                StreamingPlainText(text, style)
            }
        }
        return
    }
    // Table lines (leading `|`, outside fences) render unwrapped inside a
    // horizontal scroll instead of wrapping mid-cell and crushing the
    // table into a narrow column. All other lines keep normal word
    // wrapping in a single highlighted Text.
    val segments = remember(text) { splitTableSegments(text) }
    SelectionContainer(modifier = modifier) {
        Column(Modifier.semantics { contentDescription = "Markdown preview" }) {
            for ((segmentText, isTable) in segments) {
                val annotated = remember(segmentText, usePlain, scheme.primary, scheme.onSurfaceVariant, scheme.surfaceVariant) {
                    if (usePlain) {
                        AnnotatedString(segmentText)
                    } else {
                        MarkdownHighlight.highlight(
                            markdown = segmentText,
                            primary = scheme.onSurface,
                            secondary = scheme.onSurfaceVariant,
                            link = scheme.primary,
                            codeBackground = scheme.surfaceVariant,
                        )
                    }
                }
                if (isTable) {
                    Text(
                        text = annotated,
                        style = style,
                        softWrap = false,
                        modifier = Modifier.horizontalScroll(rememberScrollState()),
                    )
                } else {
                    Text(text = annotated, style = style)
                }
            }
        }
    }
}

/**
 * Split [text] into alternating (text, isTableLine) runs. A table run is
 * consecutive lines starting with `|`; lines inside fenced code blocks
 * are never table lines.
 */
private fun splitTableSegments(text: String): List<Pair<String, Boolean>> {
    if (!text.contains('\n')) return listOf(text to text.trimStart().startsWith("|"))
    val out = mutableListOf<Pair<String, Boolean>>()
    val buf = StringBuilder()
    var bufIsTable: Boolean? = null
    var inFence = false
    fun flush() {
        val kind = bufIsTable ?: return
        if (buf.isNotEmpty()) out.add(buf.toString() to kind)
        buf.setLength(0)
        bufIsTable = null
    }
    val lines = text.split("\n")
    lines.forEachIndexed { index, line ->
        if (line.trimStart().startsWith("```")) inFence = !inFence
        val isTable = !inFence && line.trimStart().startsWith("|")
        if (bufIsTable == null) bufIsTable = isTable
        if (isTable != bufIsTable) {
            flush()
            bufIsTable = isTable
        }
        buf.append(line)
        if (index < lines.lastIndex) buf.append("\n")
    }
    flush()
    return out
}
