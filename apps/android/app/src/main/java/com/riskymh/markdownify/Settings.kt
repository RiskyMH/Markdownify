package com.riskymh.markdownify

import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.net.Uri
import android.util.Log
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ButtonGroupDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.ToggleButton
import androidx.compose.material3.ToggleButtonDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

/** SharedPreferences keys for persisted settings. */
object SettingsKeys {
    const val PREFS = "settings"
    const val SPEECH_ENGINE = "speechEngine"
    const val RICH_TEXT_ENGINE = "richTextEngine"
    const val PDF_ENGINE = "pdfEngine"
    const val VIDEO_ENGINE = "videoEngine"
    const val DETECT_MODE = "detectMode"
    const val UNKNOWN_ENGINE = "unknownEngine"
    const val ENRICH_PDF = "enrichPDF"
    const val ENRICH_OFFICE = "enrichOffice"
    const val ENRICH_PDF_META = "enrichPDFMeta"
    const val ENRICH_MEDIA = "enrichMedia"
    const val REFLOW_BY_DEFAULT = "reflowByDefault"
    const val REFLOW_MODE = "reflowMode"
    const val CAT_DOCUMENT = "cat_document"
    const val CAT_IMAGE = "cat_image"
    const val CAT_AUDIO = "cat_audio"
    const val CAT_ARCHIVE = "cat_archive"
    const val CAT_TEXT = "cat_text"
    const val CAT_DATA = "cat_data"
}

fun settingsPrefs(context: Context): SharedPreferences =
    context.getSharedPreferences(SettingsKeys.PREFS, Context.MODE_PRIVATE)

/** Push persisted values into the core (startup + on change). */
object SettingsApplier {
    /**
     * One-time materialization of defaults for keys the UI does not show
     * (and the Android-only reflow mode), called from JobStore's init.
     * Each key is written only when absent, so a user choice is never
     * overwritten on later launches.
     */
    fun materializeDefaults(context: Context) {
        val prefs = settingsPrefs(context)
        val editor = prefs.edit()
        if (!prefs.contains(SettingsKeys.REFLOW_MODE)) {
            editor.putString(SettingsKeys.REFLOW_MODE, "heuristic")
        }
        if (!prefs.contains(SettingsKeys.SPEECH_ENGINE)) {
            editor.putString(SettingsKeys.SPEECH_ENGINE, "auto")
        }
        if (!prefs.contains(SettingsKeys.RICH_TEXT_ENGINE)) {
            editor.putString(SettingsKeys.RICH_TEXT_ENGINE, "rust")
        }
        if (!prefs.contains(SettingsKeys.UNKNOWN_ENGINE)) {
            editor.putString(SettingsKeys.UNKNOWN_ENGINE, "preview")
        }
        editor.apply()
    }

    fun applyAll(context: Context) {
        val prefs = settingsPrefs(context)
        // The core reports rejection with false; ignoring it left settings
        // silently unapplied.
        fun apply(label: String, ok: Boolean) {
            if (!ok) Log.w("SettingsApplier", "Core rejected $label")
        }
        for ((category, key) in listOf(
            "document" to SettingsKeys.CAT_DOCUMENT,
            "image" to SettingsKeys.CAT_IMAGE,
            "audio" to SettingsKeys.CAT_AUDIO,
            "archive" to SettingsKeys.CAT_ARCHIVE,
            "text" to SettingsKeys.CAT_TEXT,
            "data" to SettingsKeys.CAT_DATA,
        )) {
            apply(
                "category $category",
                CoreBridge.setCategoryEnabled(category, prefs.getBoolean(key, true)),
            )
        }
        apply("enrichment pdf", CoreBridge.setFormatEnrichment("pdf", prefs.getBoolean(SettingsKeys.ENRICH_PDF, true)))
        apply("enrichment office", CoreBridge.setFormatEnrichment("office", prefs.getBoolean(SettingsKeys.ENRICH_OFFICE, true)))
        apply("enrichment pdfmeta", CoreBridge.setFormatEnrichment("pdfmeta", prefs.getBoolean(SettingsKeys.ENRICH_PDF_META, true)))
        apply("enrichment media", CoreBridge.setFormatEnrichment("media", prefs.getBoolean(SettingsKeys.ENRICH_MEDIA, true)))
        // Only the host speech engine exists on Android: analyzer/classic
        // are Apple modes, so a stored one is clamped back to auto.
        val speechEngine = prefs.getString(SettingsKeys.SPEECH_ENGINE, "auto")
            ?.takeIf { it == "auto" } ?: "auto"
        apply("speech engine", CoreBridge.setSpeechEngine(speechEngine))
        apply("parser richtext", CoreBridge.setParserEngine("richtext", "rust"))
        // A stored value may name an engine this device cannot run: clamp
        // to what this device supports before pushing it.
        val caps = CoreBridge.capabilities()
        val pdfEngine = prefs.getString(SettingsKeys.PDF_ENGINE, "pdfkit") ?: "pdfkit"
        val pdfClamped = if (caps != null && (!caps.hasPdfRenderer || !caps.hasOcr)) "text" else pdfEngine
        apply("parser pdf", CoreBridge.setParserEngine("pdf", pdfClamped))
        val videoEngine = prefs.getString(SettingsKeys.VIDEO_ENGINE, "captions") ?: "captions"
        val videoClamped = if (caps?.hasSpeech == false) "captions" else videoEngine
        apply("parser video", CoreBridge.setParserEngine("video", videoClamped))
        apply(
            "parser detect",
            CoreBridge.setParserEngine(
                "detect", prefs.getString(SettingsKeys.DETECT_MODE, "auto") ?: "auto",
            ),
        )
        // Spotlight is an Apple-only engine; Android always uses the
        // core's readable header preview.
        apply("parser unknown", CoreBridge.setParserEngine("unknown", "preview"))
    }
}

/**
 * Settings content hosted in a ModalBottomSheet identical in mechanism
 * to the inspector sheet (see MarkdownifyApp): settings only affect future
 * conversions, so it overlays the current screen instead of replacing
 * it as a page. Header is the sheet drag handle (drawn by the sheet) +
 * "Settings" title only — NO close button: dismissal is swipe-down,
 * scrim tap, or system Back. Fills the sheet; body scrolls internally.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsScreen() {
    val context = androidx.compose.ui.platform.LocalContext.current
    val prefs = remember { settingsPrefs(context) }
    // Installed package version (the Gradle versionName composed from
    // VERSION + the commit SHA); read from the manifest, not hardcoded.
    val packageVersion = remember {
        runCatching {
            context.packageManager.getPackageInfo(context.packageName, 0).versionName
        }.getOrNull() ?: "unknown"
    }
    // Engine availability on this device (registered host engines). Null
    // means the core could not answer: keep every option visible then.
    val caps = remember { CoreBridge.capabilities() }

    // Height comes from the hosting sheet; the body scrolls inside it.
    Column(Modifier.fillMaxWidth()) {
        Column(
            // Top padding matches the inspector sheet's measured
            // handle-to-first-text gap (~59dp) so both sheets start their
            // content at the same place; 27dp lands within ~1dp.
            Modifier.fillMaxWidth().padding(start = 20.dp, end = 8.dp, top = 27.dp, bottom = 4.dp),
        ) {
            Text(
                "Settings",
                style = MaterialTheme.typography.titleLarge,
            )
            // Screen subtitle: settings only affect files opened later.
            Text(
                "Applies to newly opened files.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(top = 2.dp),
            )
        }
        Column(
            Modifier.fillMaxSize().verticalScroll(rememberScrollState())
                .padding(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 8.dp)
                // Real navigation-bar inset at scroll end: the modal
                // sheet window handles insets at the bottom; this
                // guarantees the last row clears the 3-button bar.
                .navigationBarsPadding(),
            verticalArrangement = androidx.compose.foundation.layout.Arrangement.spacedBy(4.dp),
        ) {
            val hasOcr = caps?.hasOcr != false
            val hasSpeech = caps?.hasSpeech != false
            val canRenderPdfPages = caps?.hasPdfRenderer != false && hasOcr
            val hasMediaMetadata = caps?.hasMediaMetadata != false
            val hasAiReflow = caps?.hasAiReflow == true
            SectionCard("Engines") {
                // OCR engine modes (auto/document/classic) are an Apple-only
                // concept: Android has exactly one engine, ML Kit. Show it as
                // a one-option select (same widget as every other engine row)
                // with no backing preference - there is nothing to choose.
                if (hasOcr) {
                    EnumRow(
                        label = "Image OCR",
                        options = listOf(
                            Triple("mlkit", "ML Kit (system)", "On-device text recognition"),
                        ),
                        default = "mlkit",
                    )
                    CardDivider()
                } else {
                    InfoRow("Image OCR is not available on this device.")
                    CardDivider()
                }
                EnumRow(
                    label = "PDF engine",
                    options = if (canRenderPdfPages) listOf(
                        Triple("pdfkit", "OCR pages", "OCR scanned pages"),
                        Triple("text", "Text only", "Text layer only"),
                    ) else listOf(
                        Triple("text", "Text only", "Text layer only"),
                    ),
                    prefs = prefs, key = SettingsKeys.PDF_ENGINE, default = "pdfkit",
                    onApply = { CoreBridge.setParserEngine("pdf", it) },
                    clamp = { if (it == "pdfkit" && !canRenderPdfPages) "text" else it },
                )
                CardDivider()
                EnumRow(
                    label = "Video",
                    options = if (hasSpeech) listOf(
                        Triple("captions", "Captions", "Embedded captions first"),
                        Triple("transcribe", "Transcribe", "Always transcribe audio"),
                    ) else listOf(
                        Triple("captions", "Captions", "Embedded captions"),
                    ),
                    prefs = prefs, key = SettingsKeys.VIDEO_ENGINE, default = "captions",
                    onApply = { CoreBridge.setParserEngine("video", it) },
                    clamp = { if (it == "transcribe" && !hasSpeech) "captions" else it },
                )
                CardDivider()
                if (hasSpeech) {
                    EnumRow(
                        label = "Speech",
                        options = listOf(
                            Triple("auto", "ML Kit (system)", "On-device speech recognition"),
                        ),
                        prefs = prefs, key = SettingsKeys.SPEECH_ENGINE, default = "auto",
                        onApply = { CoreBridge.setSpeechEngine(it) },
                        clamp = { "auto" },
                    )
                } else {
                    InfoRow("Speech transcription is not available on this device.")
                }
                CardDivider()
                EnumRow(
                    label = "Documents & contacts",
                    options = listOf(
                        Triple("rust", "Rust parser", "Built-in document and contact parsers"),
                    ),
                    prefs = prefs, key = SettingsKeys.RICH_TEXT_ENGINE, default = "rust",
                    onApply = { CoreBridge.setParserEngine("richtext", it) },
                    clamp = { "rust" },
                )
                CardDivider()
                EnumRow(
                    label = "Unknown files",
                    options = listOf(
                        Triple("preview", "Header preview", "Readable header preview in the core"),
                    ),
                    prefs = prefs, key = SettingsKeys.UNKNOWN_ENGINE, default = "preview",
                    onApply = { CoreBridge.setParserEngine("unknown", it) },
                    clamp = { "preview" },
                )
                CardDivider()
                EnumRow(
                    label = "File type detection",
                    options = listOf(
                        Triple("auto", "Auto", "Automatic (content + extension)"),
                        Triple("extension", "Extension", "Filename extension only"),
                    ),
                    prefs = prefs, key = SettingsKeys.DETECT_MODE, default = "auto",
                    onApply = { CoreBridge.setParserEngine("detect", it) },
                )
            }

            SectionCard("Reflow") {
                SwitchRow(
                    label = "Reflow new files by default",
                    prefs = prefs, key = SettingsKeys.REFLOW_BY_DEFAULT, default = false,
                )
                InfoRow(
                    if (hasAiReflow) "AI reflow is available on this device; the heuristic runs otherwise."
                    else "Heuristic reflow only; AI reflow is not available on this device.",
                )
            }

            SectionCard("Extraction") {
                SwitchRow(
                    label = "OCR images embedded in PDFs",
                    prefs = prefs, key = SettingsKeys.ENRICH_PDF, default = true,
                    onApply = { CoreBridge.setFormatEnrichment("pdf", it) },
                )
                CardDivider()
                SwitchRow(
                    label = "OCR attachments in Office documents",
                    prefs = prefs, key = SettingsKeys.ENRICH_OFFICE, default = true,
                    onApply = { CoreBridge.setFormatEnrichment("office", it) },
                )
                CardDivider()
                SwitchRow(
                    label = "Include PDF document metadata (Title/Author/…)",
                    prefs = prefs, key = SettingsKeys.ENRICH_PDF_META, default = true,
                    onApply = { CoreBridge.setFormatEnrichment("pdfmeta", it) },
                )
                CardDivider()
                if (hasMediaMetadata) {
                    SwitchRow(
                        label = "Include media metadata (title/artist/album)",
                        prefs = prefs, key = SettingsKeys.ENRICH_MEDIA, default = true,
                        onApply = { CoreBridge.setFormatEnrichment("media", it) },
                    )
                } else {
                    InfoRow("Media metadata is not available on this device.")
                }
            }

            SectionCard("Formats") {
                SwitchRow(
                    label = "Documents (PDF, DOCX, EPUB…)",
                    prefs = prefs, key = SettingsKeys.CAT_DOCUMENT, default = true,
                    onApply = { CoreBridge.setCategoryEnabled("document", it) },
                )
                CardDivider()
                SwitchRow(
                    label = "Images (OCR)",
                    prefs = prefs, key = SettingsKeys.CAT_IMAGE, default = true,
                    onApply = { CoreBridge.setCategoryEnabled("image", it) },
                )
                CardDivider()
                SwitchRow(
                    label = "Audio & Video (transcription)",
                    prefs = prefs, key = SettingsKeys.CAT_AUDIO, default = true,
                    onApply = { CoreBridge.setCategoryEnabled("audio", it) },
                )
                CardDivider()
                SwitchRow(
                    label = "Archives (ZIP/TAR…)",
                    prefs = prefs, key = SettingsKeys.CAT_ARCHIVE, default = true,
                    onApply = { CoreBridge.setCategoryEnabled("archive", it) },
                )
                CardDivider()
                SwitchRow(
                    label = "Text & Code",
                    prefs = prefs, key = SettingsKeys.CAT_TEXT, default = true,
                    onApply = { CoreBridge.setCategoryEnabled("text", it) },
                )
                CardDivider()
                SwitchRow(
                    label = "Data (JSON, CSV, SQLite…)",
                    prefs = prefs, key = SettingsKeys.CAT_DATA, default = true,
                    onApply = { CoreBridge.setCategoryEnabled("data", it) },
                )
            }
            SectionCard("About") {
                InfoRow("Markdownify $packageVersion")
                // The name is the link; the URL is not repeated.
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 16.dp, end = 16.dp, bottom = 8.dp),
                ) {
                    Text("by ", style = MaterialTheme.typography.bodyMedium)
                    Text(
                        "RiskyMH",
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.primary,
                        modifier = Modifier.clickable {
                            runCatching {
                                context.startActivity(
                                    Intent(Intent.ACTION_VIEW, Uri.parse("https://riskymh.dev")),
                                )
                            }
                        },
                    )
                }
            }
        }
    }
}

@Composable
private fun SectionCard(title: String, content: @Composable () -> Unit) {
    // Form language: small-caps grey section header above the grouped
    // card. 1dp elevation keeps the card visible against the pane in
    // light mode.
    Column(Modifier.fillMaxWidth()) {
        Text(
            title.uppercase(),
            style = MaterialTheme.typography.titleSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(start = 4.dp, end = 4.dp, top = 20.dp, bottom = 8.dp),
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
private fun InfoRow(text: String) {
    Text(
        text,
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        maxLines = 2,
        overflow = TextOverflow.Ellipsis,
        modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 8.dp),
    )
}

@Composable
private fun SwitchRow(
    label: String,
    prefs: SharedPreferences,
    key: String,
    default: Boolean,
    onApply: ((Boolean) -> Unit)? = null,
) {
    var checked by remember(key) { mutableStateOf(prefs.getBoolean(key, default)) }
    ListItem(
        headlineContent = { Text(label, style = MaterialTheme.typography.bodyLarge, maxLines = 2) },
        trailingContent = {
            Switch(
                checked = checked,
                onCheckedChange = { value ->
                    checked = value
                    prefs.edit().putBoolean(key, value).apply()
                    onApply?.invoke(value)
                },
            )
        },
        colors = ListItemDefaults.colors(containerColor = Color.Transparent),
        modifier = Modifier.fillMaxWidth(),
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun EnumRow(
    label: String,
    options: List<Triple<String, String, String>>,
    default: String,
    // Null prefs/key for a fixed one-option row (nothing to persist).
    prefs: SharedPreferences? = null,
    key: String? = null,
    onApply: (String) -> Unit = {},
    optionEnabled: (String) -> Boolean = { true },
    // Stored choices from another device / a missing engine are clamped to
    // what this device can run before they are shown as selected.
    clamp: (String) -> String = { it },
) {
    var chosen by remember(key) {
        val stored = if (prefs != null && key != null) prefs.getString(key, default) ?: default else default
        mutableStateOf(clamp(stored))
    }
    val currentLong = options.firstOrNull { it.first == chosen }?.third ?: chosen
    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp)) {
        Text(label, style = MaterialTheme.typography.bodyLarge)
        // ButtonGroup lays the segments out together: a standalone Row of
        // buttons lets the checked segment morph into a full pill over its
        // neighbours' square inner corners. In the group, widths and shapes
        // morph coordinately, so inner corners stay square in both states
        // and only the outer ends round.
        androidx.compose.material3.ButtonGroup(
            overflowIndicator = {},
            modifier = Modifier.fillMaxWidth().padding(top = 12.dp),
            horizontalArrangement = androidx.compose.foundation.layout.Arrangement.spacedBy(
                ButtonGroupDefaults.ConnectedSpaceBetween,
            ),
        ) {
            options.forEachIndexed { index, (value, shortLabel, _) ->
                // customItem keeps our tonal colors/shapes while the group
                // lays out the segments together; toggleableItem would force
                // the default saturated-primary selected pill.
                customItem(
                    menuContent = {},
                    buttonGroupContent = {
                    ToggleButton(
                        // Accent discipline: the selected segment is tonal
                        // secondaryContainer (never saturated primary);
                        // unselected sits one step below the card surface.
                        colors = ToggleButtonDefaults.colors(
                            containerColor = MaterialTheme.colorScheme.surfaceContainerHigh,
                            contentColor = MaterialTheme.colorScheme.onSurfaceVariant,
                            checkedContainerColor = MaterialTheme.colorScheme.secondaryContainer,
                            checkedContentColor = MaterialTheme.colorScheme.onSecondaryContainer,
                        ),
                        checked = chosen == value,
                        enabled = optionEnabled(value),
                        onCheckedChange = { checked ->
                            if (checked) {
                                chosen = value
                                if (prefs != null && key != null) {
                                    prefs.edit().putString(key, value).apply()
                                }
                                onApply(value)
                            }
                        },
                        // Fixed connected shapes in both states: the
                        // default checked shape morphs the selected segment
                        // into a standalone pill over its neighbours.
                        // Pinning checked == unchecked keeps inner corners
                        // square; only the outer ends round.
                        shapes = when (index) {
                            0 -> ButtonGroupDefaults.connectedLeadingButtonShapes().let {
                                it.copy(checkedShape = it.shape)
                            }
                            options.lastIndex -> ButtonGroupDefaults.connectedTrailingButtonShapes().let {
                                it.copy(checkedShape = it.shape)
                            }
                            else -> ButtonGroupDefaults.connectedMiddleButtonShapes().let {
                                it.copy(checkedShape = it.shape)
                            }
                        },
                        modifier = Modifier.height(40.dp).semantics { role = Role.RadioButton },
                    ) {
                        Text(shortLabel, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                    },
                )
            }
        }
        Text(
            currentLong,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.padding(top = 6.dp),
        )
    }
}
