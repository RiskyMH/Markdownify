package com.riskymh.markdownify

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.util.Log
import android.webkit.MimeTypeMap
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.draganddrop.dragAndDropTarget
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.automirrored.filled.Launch
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.automirrored.filled.FormatAlignLeft
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Share
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExperimentalMaterial3ExpressiveApi
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.IconToggleButton
import androidx.compose.material3.LoadingIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SearchBarDefaults
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.VerticalDivider
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draganddrop.DragAndDropEvent
import androidx.compose.ui.draganddrop.DragAndDropTarget
import androidx.compose.ui.draganddrop.mimeTypes
import androidx.compose.ui.draganddrop.toAndroidDragEvent
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.currentBackStackEntryAsState
import androidx.navigation.compose.rememberNavController
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.content.FileProvider
import androidx.documentfile.provider.DocumentFile
import androidx.lifecycle.viewmodel.compose.viewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File

// NavHost destinations. String routes, arg-free by design: detail reads
// JobStore.detailJobs/selection, so routing carries no arguments (typed
// destinations would need the kotlinx-serialization plugin, which this
// build does not apply).
private const val ROUTE_LIST = "list"
private const val ROUTE_DETAIL = "detail"

/** Width at which the list/detail split becomes a two-pane layout. */
private val WIDE_BREAKPOINT = 600.dp

@OptIn(
    ExperimentalMaterial3Api::class,
    ExperimentalMaterial3ExpressiveApi::class,
    androidx.compose.foundation.ExperimentalFoundationApi::class,
)
@Composable
fun MarkdownifyApp(
    startupError: String?,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val snackbar = remember { SnackbarHostState() }
    // Activity-scoped ViewModel: the session list and every conversion
    // survive rotation, and the store's scope is cancelled once in
    // onCleared instead of leaking on each recreation.
    val store = viewModel<JobStoreViewModel>().store

    // NavHost is the single navigation state machine (list start / detail
    // compact-only); the settings sheet is an overlay, not a destination.
    // JobStore stays the single source of truth for data+selection and is
    // passed into destinations unchanged.
    val navController = rememberNavController()
    val navBackStackEntry by navController.currentBackStackEntryAsState()
    val currentRoute = navBackStackEntry?.destination?.route
    // Settings sheet: a boolean plus a conditionally-composed stock modal
    // sheet (default 50% partial anchor, draggable to full or closed).
    var showSettings by remember { mutableStateOf(false) }

    // NavHost transition lambdas are not @Composable, so capture the
    // theme motion scheme here (component-default specs only; see NavHost).
    val motionScheme = MaterialTheme.motionScheme

    // Wide-breakpoint snapshot for the (non-composable) intent/drop
    // effects; layout itself derives wide from BoxWithConstraints below.
    val configWide = LocalConfiguration.current.screenWidthDp.dp >= WIDE_BREAKPOINT

    fun openDetail() {
        if (navController.currentDestination?.route != ROUTE_DETAIL) {
            navController.navigate(ROUTE_DETAIL) { launchSingleTop = true }
        }
    }

    fun openSettings() {
        showSettings = true
    }

    // Drag-and-drop ingest: drops route through the same path as SEND
    // intents — URIs via copyUriToCache, tree URIs via the folder import
    // (copyTree + convertFolder), text/URLs via ingestText (URL download
    // built in). Permissions for the dropped grant are requested before
    // reading any URI (required by the platform) and released after the
    // copy completes.
    fun onDropIngest(event: DragAndDropEvent) {
        val androidEvent = event.toAndroidDragEvent()
        val clip = androidEvent.clipData ?: return
        val activity = context as? android.app.Activity ?: return
        val permissions = runCatching { activity.requestDragAndDropPermissions(androidEvent) }.getOrNull()
        val uris = mutableListOf<Uri>()
        val texts = mutableListOf<String>()
        for (i in 0 until clip.itemCount) {
            val item = clip.getItemAt(i)
            val itemUri = item.uri
            if (itemUri != null) {
                uris.add(itemUri)
            } else {
                item.coerceToText(context)?.toString()?.takeIf { it.isNotBlank() }?.let { texts.add(it) }
            }
        }
        if (uris.isEmpty() && texts.isEmpty()) {
            runCatching { permissions?.release() }
            return
        }
        scope.launch {
            try {
                val (files, folder, skipped) = withContext(Dispatchers.IO) {
                    val out = mutableListOf<File>()
                    var folderPair: Pair<File, String>? = null
                    var skipped = 0
                    for (uri in uris) {
                        if (android.provider.DocumentsContract.isTreeUri(uri)) {
                            val tree = DocumentFile.fromTreeUri(context, uri)
                            val input = newBatchDir(context)
                            if (!copyTree(context, tree, input)) {
                                Log.w("Markdownify", "Folder drop copy was incomplete")
                                skipped++
                            }
                            folderPair = input to (tree?.name ?: "Folder")
                        } else {
                            val cached = copyUriToCache(context, uri)
                            if (cached == null) skipped++ else out.add(cached)
                        }
                    }
                    for (text in texts) ingestText(context, text)?.let { out.add(it) }
                    Triple(out, folderPair, skipped)
                }
                if (skipped > 0) store.notify("Some dropped files could not be imported")
                folder?.let { store.convertFolder(it.first, it.second) }
                // convertFiles selects the new jobs and requests detail on
                // compact; folder imports keep the current behavior.
                if (files.isNotEmpty()) store.convertFiles(files)
            } finally {
                runCatching { permissions?.release() }
            }
        }
    }

    var dragActive by remember { mutableStateOf(false) }
    val dropTarget = remember {
        object : DragAndDropTarget {
            override fun onStarted(event: DragAndDropEvent) { dragActive = true }
            override fun onEntered(event: DragAndDropEvent) { dragActive = true }
            override fun onExited(event: DragAndDropEvent) { dragActive = false }
            override fun onEnded(event: DragAndDropEvent) { dragActive = false }
            override fun onDrop(event: DragAndDropEvent): Boolean {
                onDropIngest(event)
                dragActive = false
                return true
            }
        }
    }

    // Settings presentation: a boolean plus the stock ModalBottomSheet,
    // composed inside the Scaffold content as a sibling of the NavHost, so
    // the sheet overlays the current destination instead of replacing it.
    // Sheet state is created per entry: the API cannot start Hidden, so a
    // fresh sheetState gives the slide-up on every open.

    // State-based search (material3 1.5.0): TextFieldState is the query
    // source of truth for the search field; store.searchText (the filter
    // JobStore reads) mirrors it so filter semantics are unchanged.
    val textFieldState = rememberTextFieldState()
    val keyboardController = androidx.compose.ui.platform.LocalSoftwareKeyboardController.current
    val hapticFeedback = androidx.compose.ui.platform.LocalHapticFeedback.current
    LaunchedEffect(textFieldState) {
        snapshotFlow { textFieldState.text.toString() }.collect { text ->
            if (store.searchText != text) store.searchText = text
        }
    }

    LaunchedEffect(startupError) {
        if (startupError != null) snackbar.showSnackbar(startupError)
    }

    // Save/export results are produced in the ViewModel scope (they can
    // finish after a rotation); surface them here exactly once.
    LaunchedEffect(store.uiMessage) {
        val message = store.uiMessage ?: return@LaunchedEffect
        store.consumeUiMessage()
        snackbar.showSnackbar(message)
    }

    // Incoming VIEW/SEND intents (Android-native drop/paste equivalent).
    // The payload is held by the store (ViewModel) and copied in its
    // scope, consumed only afterwards: on rotation the composition scope
    // dies but the import still finishes exactly once.
    LaunchedEffect(store.incomingUris, store.incomingTexts) {
        store.importIncoming()
    }
    // New-file handoff (intent, picker or drop): convertFiles/
    // convertFolder select the new jobs and bump openDetailRequest; on
    // compact that opens detail via the nav graph (guarded: never while
    // selecting, never on wide, never stacked twice).
    LaunchedEffect(store.openDetailRequest) {
        if (store.openDetailRequest == 0) return@LaunchedEffect
        val open = !configWide && !store.selectionMode
        store.consumeOpenDetailRequest()
        if (open) openDetail()
    }

    fun copyJobsToClipboard(targets: List<Job>) {
        val text = store.combinedText(targets)
        val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        clipboard.setPrimaryClip(ClipData.newPlainText("Markdownify Markdown", text))
    }

    fun shareJobs(targets: List<Job>) {
        val text = store.combinedText(targets)
        val subject = if (targets.size == 1) targets.first().name else "Markdownify Markdown"
        val send = Intent(Intent.ACTION_SEND).apply {
            type = "text/plain"
            putExtra(Intent.EXTRA_TEXT, text)
            putExtra(Intent.EXTRA_SUBJECT, subject)
        }
        runCatching {
            context.startActivity(Intent.createChooser(send, "Share Markdown"))
        }.onFailure { scope.launch { snackbar.showSnackbar("No app available to share Markdown") } }
    }

    fun openExternal(job: Job) {
        val file = File(job.sourcePath)
        if (!file.exists()) {
            scope.launch { snackbar.showSnackbar("The source file is no longer available") }
            return
        }
        runCatching {
            val uri = FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", file)
            val mime = MimeTypeMap.getSingleton()
                .getMimeTypeFromExtension(file.extension.lowercase()) ?: "*/*"
            val view = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, mime)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            context.startActivity(Intent.createChooser(view, "Open with"))
        }.onFailure {
            if (it is ActivityNotFoundException) {
                scope.launch { snackbar.showSnackbar("No app available to open this file") }
            } else {
                Log.e("Markdownify", "Could not open ${job.sourcePath}", it)
                scope.launch {
                    snackbar.showSnackbar("Could not open file: ${it.message ?: "unknown error"}")
                }
            }
        }
    }

    val openPicker = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenMultipleDocuments(),
    ) { uris: List<Uri> ->
        if (uris.isEmpty()) return@rememberLauncherForActivityResult
        scope.launch {
            var skipped = 0
            val files = withContext(Dispatchers.IO) {
                uris.mapNotNull {
                    copyUriToCache(context, it).also { cached -> if (cached == null) skipped++ }
                }
            }
            if (skipped > 0) store.notify("Some files could not be imported")
            if (files.isNotEmpty()) store.convertFiles(files)
        }
    }

    val folderPicker = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenDocumentTree(),
    ) { treeUri: Uri? ->
        if (treeUri == null) return@rememberLauncherForActivityResult
        scope.launch {
            val (inputDir, folderName, copiedAll) = withContext(Dispatchers.IO) {
                val input = newBatchDir(context)
                val tree = DocumentFile.fromTreeUri(context, treeUri)
                val copiedAll = copyTree(context, tree, input)
                if (!copiedAll) Log.w("Markdownify", "Folder picker copy was incomplete")
                Triple(input, tree?.name ?: "Folder", copiedAll)
            }
            if (!copiedAll) store.notify("Some files in the folder could not be imported")
            store.convertFolder(inputDir, folderName)
        }
    }

    // Pending targets live in the ViewModel-backed store, and the writes run
    // in its scope: a picker result delivered after rotation still finds
    // them (plain remember + rememberCoroutineScope lost both).
    val savePicker = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.CreateDocument("text/markdown"),
    ) { uri: Uri? ->
        if (uri == null) {
            // Picker cancelled: don't keep the job (and its output) pinned
            // for the next save.
            store.pendingSaveJob = null
            return@rememberLauncherForActivityResult
        }
        store.savePendingJob(uri)
    }

    val exportTreePicker = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenDocumentTree(),
    ) { treeUri: Uri? ->
        if (treeUri == null) {
            // Picker cancelled: drop the pending batch instead of
            // exporting it on the next tree pick.
            store.pendingExportJobs = emptyList()
            return@rememberLauncherForActivityResult
        }
        store.exportPendingJobs(treeUri)
    }

    fun saveTargets(targets: List<Job>) {
        if (targets.isEmpty()) return
        if (targets.size == 1) {
            store.pendingSaveJob = targets.first()
            val stem = targets.first().name.substringBeforeLast('.').ifEmpty { "output" }
            savePicker.launch("$stem.md")
        } else {
            store.pendingExportJobs = targets
            exportTreePicker.launch(null)
        }
    }

    // Breakpoint routing: the NavHost below is always active with "list"
    // as start destination. On wide (>=600dp) the list destination renders
    // the two-pane layout internally and selecting a job never navigates
    // (store selection drives the detail pane); on compact, selecting
    // navigates to the "detail" destination. The one remaining manual
    // BackHandler is selection-mode exit inside the list destination.
    // Detail/settings Back is NavHost pop.
    // Root drag-and-drop target: claims only system drag sessions
    // (text/uri-list, text, image, application/*), never taps/scrolls.
    BoxWithConstraints(
        Modifier.fillMaxSize().dragAndDropTarget(
            shouldStartDragAndDrop = { event ->
                event.mimeTypes().any { mime ->
                    mime == "*/*" || mime == "text/uri-list" ||
                        mime.startsWith("text/") || mime.startsWith("image/") ||
                        mime.startsWith("application/")
                }
            },
            target = dropTarget,
        ),
    ) {
        val wide = maxWidth >= WIDE_BREAKPOINT

        // Single search input: a plain docked pill field — tap focuses
        // and shows the keyboard, typing filters the list live via
        // store.searchText. No expansion, no results popup, no
        // SearchBarState (standalone InputField overload). The pill
        // background is supplied by the call-site Box clipped to the
        // pill shape; the field's own container is transparent.
        val searchInputField: @Composable () -> Unit = {
            SearchBarDefaults.InputField(
                state = textFieldState,
                onSearch = { keyboardController?.hide() },
                expanded = false,
                onExpandedChange = {},
                placeholder = {
                    Text("Search files", color = MaterialTheme.colorScheme.onSurfaceVariant)
                },
                leadingIcon = {
                    Icon(
                        Icons.Filled.Search,
                        contentDescription = "Search files",
                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                },
                trailingIcon = {
                    // Actions live inside the pill at its trailing end:
                    // clear while filtering, plus the Settings gear. No
                    // gear in the app-bar actions slot outside the pill.
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        if (textFieldState.text.isNotEmpty()) {
                            IconButton(onClick = { textFieldState.setTextAndPlaceCursorAtEnd("") }) {
                                Icon(
                                    Icons.Filled.Close,
                                    contentDescription = "Clear search",
                                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                        IconButton(onClick = { openSettings() }) {
                            Icon(
                                Icons.Outlined.Settings,
                                contentDescription = "Settings",
                                tint = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                },
            )
        }
        // One top row: the detail app bar carries filename (title) +
        // kind/size/status (subtitle) and all actions (Save filled-primary,
        // Copy/Share/Reflow/Inspector in the tonal pill). No caption or
        // action row in the body.
        val detailTitle: @Composable (Boolean) -> Unit = { stripPath ->
            val detail = store.detailJobs
            val single = detail.singleOrNull()
            Column {
                Text(
                    when {
                        detail.isEmpty() -> "Markdownify"
                        single != null -> if (stripPath) single.name.substringAfterLast('/') else single.name
                        else -> "${detail.size} files"
                    },
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                val caption = when {
                    single != null -> listOfNotNull(
                        single.kindLabel,
                        single.sizeString.ifEmpty { null },
                        single.subtitle.ifEmpty { null },
                    ).joinToString(" \u00b7 ")
                    detail.isNotEmpty() -> "${detail.size} files selected"
                    else -> ""
                }
                if (caption.isNotEmpty()) {
                    Text(
                        caption,
                        style = MaterialTheme.typography.bodySmall,
                        color = if (single?.isError == true) MaterialTheme.colorScheme.error
                            else MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
        val detailActions: @Composable () -> Unit = {
            val targets = store.selectedJobs
            val sel = store.selected
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = androidx.compose.foundation.layout.Arrangement.spacedBy(8.dp),
                modifier = Modifier.padding(end = 8.dp),
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = androidx.compose.foundation.layout.Arrangement.spacedBy(4.dp),
                    modifier = Modifier.clip(MaterialTheme.shapes.extraLarge)
                        .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                        .padding(4.dp),
                ) {
                    IconButton(
                        onClick = { copyJobsToClipboard(targets) },
                        enabled = targets.isNotEmpty(),
                        colors = IconButtonDefaults.iconButtonColors(
                            containerColor = androidx.compose.ui.graphics.Color.Transparent,
                            contentColor = MaterialTheme.colorScheme.onSurfaceVariant,
                        ),
                        modifier = Modifier.size(36.dp).semantics { contentDescription = "Copy Markdown" },
                    ) {
                        Icon(Icons.Filled.ContentCopy, contentDescription = null)
                    }
                    IconButton(
                        onClick = { shareJobs(targets) },
                        enabled = targets.isNotEmpty(),
                        colors = IconButtonDefaults.iconButtonColors(
                            containerColor = androidx.compose.ui.graphics.Color.Transparent,
                            contentColor = MaterialTheme.colorScheme.onSurfaceVariant,
                        ),
                        modifier = Modifier.size(36.dp).semantics { contentDescription = "Share Markdown" },
                    ) {
                        Icon(Icons.Filled.Share, contentDescription = null)
                    }
                    if (sel != null && !sel.isFolder) {
                        IconToggleButton(
                            checked = sel.reflowed,
                            onCheckedChange = { store.setReflowed(it, sel) },
                            colors = IconButtonDefaults.iconToggleButtonColors(
                                containerColor = androidx.compose.ui.graphics.Color.Transparent,
                                contentColor = MaterialTheme.colorScheme.onSurfaceVariant,
                                checkedContainerColor = MaterialTheme.colorScheme.secondaryContainer,
                                checkedContentColor = MaterialTheme.colorScheme.onSecondaryContainer,
                            ),
                            modifier = Modifier.size(36.dp).semantics { contentDescription = "Reflow" },
                        ) {
                            Icon(Icons.AutoMirrored.Filled.FormatAlignLeft, contentDescription = null)
                        }
                    }
                    // No settings gear in the detail pill: Settings lives
                    // only on the homepage (list app bar search pill).
                    // Detail keeps Copy/Share/Reflow/Inspector only.
                    IconButton(
                        onClick = { store.showingInspector = !store.showingInspector },
                        colors = IconButtonDefaults.iconButtonColors(
                            containerColor = androidx.compose.ui.graphics.Color.Transparent,
                            contentColor = MaterialTheme.colorScheme.onSurfaceVariant,
                        ),
                        modifier = Modifier.size(36.dp),
                    ) {
                        Icon(Icons.Outlined.Info, contentDescription = "Toggle inspector")
                    }
                }
            }
        }
        var selectionOverflow by remember { mutableStateOf(false) }

        // Surface ladder (all screens): Scaffold=surface (painted
        // full-bleed behind the transparent edge-to-edge bars), panes below
        // paint surfaceContainerLow, cards surfaceContainer.
        Scaffold(
            containerColor = MaterialTheme.colorScheme.surfaceContainerLow,
            topBar = {
                when {
                    store.selectionMode -> TopAppBar(
                        colors = androidx.compose.material3.TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.secondaryContainer, scrolledContainerColor = MaterialTheme.colorScheme.secondaryContainer),
                        title = { Text("${store.selectedIds.size} selected", maxLines = 1) },
                        navigationIcon = {
                            IconButton(onClick = { store.exitSelectionMode() }) {
                                Icon(Icons.Filled.Close, contentDescription = "Exit selection mode")
                            }
                        },
                        actions = {
                            val selTargets = store.detailJobs
                            val selPrimary = selTargets.firstOrNull()
                            val reflowOn = selTargets.isNotEmpty() && selTargets.all { it.reflowed }
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = androidx.compose.foundation.layout.Arrangement.spacedBy(8.dp),
                                modifier = Modifier.padding(end = 8.dp),
                            ) {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = androidx.compose.foundation.layout.Arrangement.spacedBy(4.dp),
                                    modifier = Modifier.clip(MaterialTheme.shapes.extraLarge)
                                        .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                                        .padding(4.dp),
                                ) {
                                    IconButton(
                                        onClick = { copyJobsToClipboard(selTargets) },
                                        enabled = selTargets.isNotEmpty(),
                                        colors = IconButtonDefaults.iconButtonColors(
                                            containerColor = androidx.compose.ui.graphics.Color.Transparent,
                                            contentColor = MaterialTheme.colorScheme.onSurfaceVariant,
                                        ),
                                        modifier = Modifier.size(36.dp).semantics { contentDescription = "Copy Markdown" },
                                    ) {
                                        Icon(Icons.Filled.ContentCopy, contentDescription = null)
                                    }
                                    IconButton(
                                        onClick = { shareJobs(selTargets) },
                                        enabled = selTargets.isNotEmpty(),
                                        colors = IconButtonDefaults.iconButtonColors(
                                            containerColor = androidx.compose.ui.graphics.Color.Transparent,
                                            contentColor = MaterialTheme.colorScheme.onSurfaceVariant,
                                        ),
                                        modifier = Modifier.size(36.dp).semantics { contentDescription = "Share Markdown" },
                                    ) {
                                        Icon(Icons.Filled.Share, contentDescription = null)
                                    }
                                    IconButton(
                                        onClick = {
                                            store.removeJobs(store.selectedIds.toList())
                                            store.exitSelectionMode()
                                        },
                                        enabled = store.selectedIds.isNotEmpty(),
                                        colors = IconButtonDefaults.iconButtonColors(
                                            containerColor = androidx.compose.ui.graphics.Color.Transparent,
                                            contentColor = MaterialTheme.colorScheme.onSurfaceVariant,
                                        ),
                                        modifier = Modifier.size(36.dp).semantics { contentDescription = "Remove" },
                                    ) {
                                        Icon(Icons.Filled.Delete, contentDescription = null)
                                    }
                                }
                                Box {
                                    IconButton(onClick = { selectionOverflow = true }) {
                                        Icon(Icons.Filled.MoreVert, contentDescription = "More actions")
                                    }
                                    DropdownMenu(
                                        expanded = selectionOverflow,
                                        onDismissRequest = { selectionOverflow = false },
                                    ) {
                                        DropdownMenuItem(
                                            text = { Text("Export to folder\u2026") },
                                            onClick = { selectionOverflow = false; saveTargets(selTargets) },
                                        )
                                        DropdownMenuItem(
                                            text = { Text(if (reflowOn) "Restore original" else "Reflow") },
                                            leadingIcon = { Icon(Icons.AutoMirrored.Filled.FormatAlignLeft, null) },
                                            onClick = {
                                                selectionOverflow = false
                                                store.setReflowedForJobs(selTargets, !reflowOn)
                                            },
                                        )
                                        DropdownMenuItem(
                                            text = { Text("Select all") },
                                            onClick = { selectionOverflow = false; store.selectAll() },
                                        )
                                        if (selTargets.any { it.isRunning || it.isPaused || it.pendingStart }) {
                                            val anyRunning = selTargets.any { it.isRunning }
                                            DropdownMenuItem(
                                                text = { Text(if (anyRunning) "Pause all" else "Resume all") },
                                                leadingIcon = {
                                                    Icon(if (anyRunning) Icons.Filled.Pause else Icons.Filled.PlayArrow, null)
                                                },
                                                onClick = {
                                                    selectionOverflow = false
                                                    if (anyRunning) {
                                                        for (t in selTargets.filter { it.isRunning || it.pendingStart }) store.togglePause(t)
                                                    } else {
                                                        for (t in selTargets.filter { it.isPaused }) store.togglePause(t)
                                                    }
                                                },
                                            )
                                        }
                                        if (selTargets.size == 1 && selPrimary != null && !selPrimary.isFolder) {
                                            DropdownMenuItem(
                                                text = { Text("Open externally") },
                                                leadingIcon = { Icon(Icons.AutoMirrored.Filled.Launch, null) },
                                                onClick = { selectionOverflow = false; openExternal(selPrimary) },
                                            )
                                        }
                                    }
                                }
                            }
                        },
                    )
                    wide -> TopAppBar(
                        colors = androidx.compose.material3.TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow, scrolledContainerColor = MaterialTheme.colorScheme.surfaceContainer),
                        title = { detailTitle(true) },
                        actions = {
                            if (store.detailJobs.isEmpty()) {
                                // No selection: inspector + settings pill.
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = androidx.compose.foundation.layout.Arrangement.spacedBy(4.dp),
                                    modifier = Modifier.padding(end = 8.dp)
                                        .clip(MaterialTheme.shapes.extraLarge)
                                        .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                                        .padding(4.dp),
                                ) {
                                    IconButton(
                                        onClick = { store.showingInspector = !store.showingInspector },
                                        colors = IconButtonDefaults.iconButtonColors(
                                            containerColor = androidx.compose.ui.graphics.Color.Transparent,
                                            contentColor = MaterialTheme.colorScheme.onSurfaceVariant,
                                        ),
                                        modifier = Modifier.size(40.dp),
                                    ) {
                                        Icon(Icons.Outlined.Info, contentDescription = "Toggle inspector")
                                    }
                                    IconButton(
                                        onClick = { openSettings() },
                                        colors = IconButtonDefaults.iconButtonColors(
                                            containerColor = androidx.compose.ui.graphics.Color.Transparent,
                                            contentColor = MaterialTheme.colorScheme.onSurfaceVariant,
                                        ),
                                        modifier = Modifier.size(40.dp),
                                    ) {
                                        Icon(Icons.Outlined.Settings, contentDescription = "Settings")
                                    }
                                }
                            } else {
                                detailActions()
                            }
                        },
                    )
                    currentRoute == ROUTE_DETAIL -> TopAppBar(
                        colors = androidx.compose.material3.TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow, scrolledContainerColor = MaterialTheme.colorScheme.surfaceContainer),
                        title = { detailTitle(false) },
                        navigationIcon = {
                            IconButton(onClick = { navController.popBackStack() }) {
                                Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back")
                            }
                        },
                        actions = { detailActions() },
                    )
                    else -> Box(
                        // statusBarsPadding: TopAppBar slots consume the
                        // status inset internally (detail/selection pages
                        // fine), but this custom pill box sits in the raw
                        // topBar slot — without it the pill overlaps the
                        // status icons. Inset + 8dp gap.
                        Modifier.fillMaxWidth().statusBarsPadding()
                            .padding(horizontal = 12.dp, vertical = 8.dp),
                    ) {
                        // Single-input search pill: surfaceContainerHigh
                        // fill with the gear inside at the trailing end,
                        // but a plain text field that never expands.
                        Box(
                            Modifier.fillMaxWidth().height(56.dp)
                                .clip(androidx.compose.foundation.shape.CircleShape)
                                .background(MaterialTheme.colorScheme.surfaceContainerHigh),
                        ) {
                            searchInputField()
                        }
                    }
                }
            },
            snackbarHost = { SnackbarHost(snackbar) },
            // One add button: a single FAB — tap opens the files picker
            // directly, long-press opens the folder tree picker. No menu,
            // no intermediate choice. Implemented as a Surface (FAB
            // styling/shape/elevation) with one combinedClickable detector:
            // FloatingActionButton's built-in onClick would add a second
            // competing click detector alongside a long-press detector.
            // Hidden on compact detail (no add action there); the settings
            // sheet is an overlay above it. Shown on the list, and on wide
            // even if the detail destination is top.
            floatingActionButton = {
                if ((currentRoute == ROUTE_LIST || (wide && currentRoute == ROUTE_DETAIL)) && !store.selectionMode) {
                    androidx.compose.material3.Surface(
                        shape = MaterialTheme.shapes.extraLarge,
                        color = MaterialTheme.colorScheme.primaryContainer,
                        contentColor = MaterialTheme.colorScheme.onPrimaryContainer,
                        shadowElevation = 6.dp,
                        modifier = Modifier.size(56.dp)
                            .semantics { contentDescription = "Open files. Press and hold to open a folder." },
                    ) {
                        Box(
                            Modifier.fillMaxSize()
                                // Tap = files, hold = folder tree. The
                                // long press fires on recognition (while
                                // still held) via combinedClickable, with a
                                // haptic tick at that moment.
                                .tapOrLongPress(
                                    onTap = { openPicker.launch(arrayOf("*/*")) },
                                    onLongPress = {
                                        hapticFeedback.performHapticFeedback(
                                            androidx.compose.ui.hapticfeedback.HapticFeedbackType.LongPress,
                                        )
                                        folderPicker.launch(null)
                                    },
                                ),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(Icons.Filled.Add, contentDescription = null)
                        }
                    }
                }
            },
        ) { padding ->
            Box(Modifier.fillMaxSize().padding(padding)) {
                // Wide two-pane layout, shared by the list destination
                // (wide start) and by detail-if-widened (rotation/unfold
                // while detail is top). Job taps here never navigate:
                // store selection drives the detail pane.
                val twoPane: @Composable () -> Unit = {
                    Row(Modifier.fillMaxSize()) {
                        JobListPane(
                            store = store,
                            onOpenExternal = { openExternal(it) },
                            textFieldState = textFieldState,
                            onJobActivated = {},
                            onOpenFiles = { openPicker.launch(arrayOf("*/*")) },
                            onOpenFolder = { folderPicker.launch(null) },
                            onClearSearch = { textFieldState.setTextAndPlaceCursorAtEnd("") },
                            modifier = Modifier.width(320.dp).fillMaxHeight(),
                        )
                        VerticalDivider()
                        DetailPane(
                            store = store,
                            onOpen = { openPicker.launch(arrayOf("*/*")) },
                            onOpenFolder = { folderPicker.launch(null) },
                            modifier = Modifier.weight(1f),
                        )
                        if (store.showingInspector) {
                            Row(Modifier.fillMaxHeight()) {
                                VerticalDivider()
                                InspectorPane(
                                    store = store,
                                    onOpenExternal = { openExternal(it) },
                                    modifier = Modifier.width(320.dp).fillMaxHeight(),
                                )
                            }
                        }
                    }
                }

                // NavHost: list start, detail compact-only. Transitions:
                // NavHost default fade+slide offsets wired to the theme
                // motion scheme's component specs (fastEffects/fastSpatial,
                // captured above) - no hand-written spec code.
                // Width is re-derived inside each destination: destination
                // content lambdas are captured by the graph, so an outer
                // `wide` value would freeze at graph-build time.
                NavHost(
                    navController = navController,
                    startDestination = ROUTE_LIST,
                    modifier = Modifier.fillMaxSize(),
                    enterTransition = {
                        fadeIn(motionScheme.fastEffectsSpec()) +
                            slideInHorizontally(motionScheme.fastSpatialSpec()) { it }
                    },
                    exitTransition = {
                        fadeOut(motionScheme.fastEffectsSpec()) +
                            slideOutHorizontally(motionScheme.fastSpatialSpec()) { -it }
                    },
                    popEnterTransition = {
                        fadeIn(motionScheme.fastEffectsSpec()) +
                            slideInHorizontally(motionScheme.fastSpatialSpec()) { -it }
                    },
                    popExitTransition = {
                        fadeOut(motionScheme.fastEffectsSpec()) +
                            slideOutHorizontally(motionScheme.fastSpatialSpec()) { it }
                    },
                ) {
                    composable(ROUTE_LIST) {
                        // The one remaining manual BackHandler: Back exits
                        // selection mode (a store-driven UI state within
                        // this destination, not a destination).
                        BackHandler(enabled = store.selectionMode) { store.exitSelectionMode() }
                        BoxWithConstraints(Modifier.fillMaxSize()) {
                            if (maxWidth >= WIDE_BREAKPOINT) {
                                twoPane()
                            } else {
                                JobListPane(
                                    store = store,
                                    onOpenExternal = { openExternal(it) },
                                    textFieldState = null,
                                    onJobActivated = { openDetail() },
                                    onOpenFiles = { openPicker.launch(arrayOf("*/*")) },
                            onOpenFolder = { folderPicker.launch(null) },
                                    onClearSearch = { textFieldState.setTextAndPlaceCursorAtEnd("") },
                                    modifier = Modifier.fillMaxSize(),
                                )
                            }
                        }
                    }
                    composable(ROUTE_DETAIL) {
                        // Compact-only in practice: every navigate(detail)
                        // call site is compact-guarded. If the window widens
                        // while this destination is top, render the two-pane
                        // layout instead of losing the list.
                        BoxWithConstraints(Modifier.fillMaxSize()) {
                            if (maxWidth >= WIDE_BREAKPOINT) {
                                twoPane()
                            } else {
                                DetailPane(
                                    store = store,
                                    onOpen = { openPicker.launch(arrayOf("*/*")) },
                                    onOpenFolder = { folderPicker.launch(null) },
                                    modifier = Modifier.fillMaxSize(),
                                )
                            }
                        }
                    }
                }

                // Expressive LoadingIndicator for the primary selected
                // running job (honest-percent rule), overlaid at
                // top-center so it never reflows the panes. Its own
                // composable keeps its state reads from recomposing the
                // Scaffold content that hosts the NavHost.
                PrimaryProgressOverlay(
                    store,
                    Modifier.align(Alignment.TopCenter).padding(top = 8.dp),
                )

                // Floating progress pill, bottom-center. On the compact
                // list it lifts above the FAB row; on detail/wide there is
                // no FAB conflict on the bottom edge.
                ProgressPill(
                    store,
                    Modifier.align(Alignment.BottomCenter).padding(
                        start = 16.dp,
                        end = if (wide) 104.dp else 16.dp,
                        bottom = if (!wide && currentRoute != ROUTE_DETAIL) 88.dp else 16.dp,
                    ),
                )

                if (!wide && store.showingInspector) {
                    ModalBottomSheet(
                        onDismissRequest = { store.showingInspector = false },
                    ) {
                        InspectorPane(
                            store = store,
                            onOpenExternal = { openExternal(it) },
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }
                }

                // Settings: plain stock modal sheet. Default sheet state
                // (the 50% partial anchor) is kept on purpose: it is the
                // platform behavior, and the modal API has no public way to
                // move that anchor. Back/scrim/swipe dismissal come from the
                // sheet window.
                if (showSettings) {
                    ModalBottomSheet(
                        onDismissRequest = { showSettings = false },
                        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = false),
                    ) {
                        SettingsScreen()
                    }
                }
            }
        }

        // Drop overlay: accent border + label while a drag is over the
        // window. Purely visual (no pointer input) — taps/scrolls pass
        // through to the content below untouched.
        if (dragActive) {
            Box(
                Modifier.fillMaxSize()
                    .border(3.dp, MaterialTheme.colorScheme.primary)
                    .padding(12.dp)
                    .semantics { contentDescription = "Drop to convert" },
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    "Drop to convert",
                    style = MaterialTheme.typography.titleMedium,
                    color = MaterialTheme.colorScheme.onSurface,
                    modifier = Modifier
                        .clip(MaterialTheme.shapes.medium)
                        .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                        .padding(horizontal = 20.dp, vertical = 12.dp),
                )
            }
        }
    }
}

/** Top-center progress indicator for the primary running job. */
@OptIn(ExperimentalMaterial3ExpressiveApi::class)
@Composable
private fun PrimaryProgressOverlay(store: JobStore, modifier: Modifier = Modifier) {
    val primary = store.selected?.takeIf { it.isRunning } ?: return
    // Snapshot the percent now: the progress lambda runs in the layout
    // phase, after a later batch may have set percent=null.
    val pct = primary.percent
    if (pct != null) {
        LoadingIndicator(progress = { (pct / 100f).coerceIn(0f, 1f) }, modifier = modifier)
    } else {
        LoadingIndicator(modifier = modifier)
    }
}
