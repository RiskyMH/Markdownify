package com.riskymh.markdownify

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Error
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SearchBarDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

/**
 * Job list. On wide layouts this pane hosts the single search input in
 * its header (plain pill field, no expansion); on compact the search
 * field is the app bar (see MarkdownifyApp) so [textFieldState] is null
 * there and no second search row is composed.
 */
@OptIn(ExperimentalFoundationApi::class, ExperimentalMaterial3Api::class)
@Composable
fun JobListPane(
    store: JobStore,
    onOpenExternal: (Job) -> Unit,
    textFieldState: TextFieldState?,
    onJobActivated: () -> Unit,
    modifier: Modifier = Modifier,
    onOpenFiles: () -> Unit = {},
    onOpenFolder: () -> Unit = {},
    onClearSearch: () -> Unit = {},
) {
    // Surface ladder: pane at surfaceContainerLow (opaque, fillMaxSize so
    // no region falls through to the window/Scaffold), cards one step up
    // at surfaceContainer, selected rows at secondaryContainer.
    Column(modifier.fillMaxSize().background(MaterialTheme.colorScheme.surfaceContainerLow)) {
        if (textFieldState != null) {
            // Single-input pill (same field as the compact app bar):
            // tap focuses, typing filters via store.searchText, no popup.
            Box(
                Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp)
                    .height(56.dp)
                    .clip(androidx.compose.foundation.shape.CircleShape)
                    .background(MaterialTheme.colorScheme.surfaceContainerHigh),
            ) {
                SearchBarDefaults.InputField(
                    state = textFieldState,
                    onSearch = {},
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
                        if (textFieldState.text.isNotEmpty()) {
                            IconButton(onClick = { textFieldState.setTextAndPlaceCursorAtEnd("") }) {
                                Icon(
                                    Icons.Filled.Close,
                                    contentDescription = "Clear search",
                                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                    },
                )
            }
        }
        // Derived (not rebuilt per recomposition): filters run only when
        // jobs/search/expansion actually change.
        val topLevel by remember { derivedStateOf { store.visibleTopLevelJobs() } }
        if (store.jobs.isEmpty()) {
            Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                EmptyState(
                    title = "No files yet",
                    description = "Open files or a folder to convert them to Markdown.",
                    primaryLabel = "Open Files…",
                    onPrimary = onOpenFiles,
                    onLongPrimary = onOpenFolder,
                )
            }
        } else if (topLevel.isEmpty()) {
            Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                EmptyState(
                    title = "No matching files",
                    description = "No files match your search.",
                    primaryLabel = "Clear search",
                    onPrimary = onClearSearch,
                )
            }
        } else {
            val rows by remember {
                derivedStateOf {
                    // Read the list size too: adding a child to a folder
                    // changes neither topLevel nor the plain children index,
                    // so without this the derived rows would stay cached.
                    store.jobs.size
                    val out = mutableListOf<Pair<Job, Int>>()
                    for (job in topLevel) {
                        out.add(job to 0)
                        if (job.isFolder) {
                            for (child in store.childrenOf(job)) {
                                if (store.childVisible(child, job)) out.add(child to 1)
                            }
                        }
                    }
                    out
                }
            }
            // Flush single-line rows directly on the pane surface: no
            // per-item cards, no grouped card box. Selected row =
            // secondaryContainer rounded-medium inset 8dp; hairline
            // outlineVariant dividers inset to the text start.
            LazyColumn(
                Modifier.weight(1f).fillMaxWidth(),
                contentPadding = PaddingValues(top = 4.dp, bottom = 16.dp),
                verticalArrangement = Arrangement.spacedBy(0.dp),
            ) {
                itemsIndexed(rows, key = { _, item -> item.first.id }) { _, (job, depth) ->
                    // Per-row derived state: each row subscribes to the
                    // selection sets, but only invalidates when ITS boolean
                    // changes (a raw read recomposed every row on any pick).
                    val inSelection by remember(job.id) {
                        derivedStateOf { store.selectedIds.contains(job.id) }
                    }
                    // In selection mode only picked rows highlight; outside
                    // it the single preview selection highlights as before.
                    val isSelected by remember(job.id) {
                        derivedStateOf {
                            if (store.selectionMode) inSelection
                            else inSelection || job.id == store.selectedId
                        }
                    }
                    // Folder rows show only live aggregate text (running or
                    // paused); their file count lives in the trailing badge
                    // and a finished folder is one clean line. Every other
                    // row shows only the live subtitle.
                    val subtitle = when {
                        job.isFolder -> if (job.isRunning || job.isPaused) {
                            listOf(job.status, job.statusDetail)
                                .filter { it.isNotEmpty() }
                                .distinct()
                                .joinToString(" \u00b7 ")
                        } else {
                            ""
                        }
                        else -> job.subtitle
                    }
                    val folderFileCount =
                        if (job.isFolder) store.childrenOf(job).size else 0
                    Box(
                        Modifier.fillMaxWidth()
                            .padding(start = 8.dp + 24.dp * depth, end = 8.dp)
                            .clip(MaterialTheme.shapes.medium)
                            .background(
                                if (isSelected) MaterialTheme.colorScheme.secondaryContainer
                                else Color.Transparent,
                            ),
                    ) {
                        ListItem(
                            modifier = Modifier.fillMaxWidth()
                                .combinedClickable(
                                    onClick = {
                                        if (store.selectionMode) {
                                            store.toggleInSelection(job.id)
                                        } else {
                                            store.select(job.id)
                                            onJobActivated()
                                        }
                                    },
                                    onDoubleClick = {
                                        if (!store.selectionMode && !job.isFolder) onOpenExternal(job)
                                    },
                                    // Long-press enters/toggles multi-select
                                    // mode (Gmail/Photos pattern) — no context menu.
                                    onLongClick = {
                                        if (store.selectionMode) store.toggleInSelection(job.id)
                                        else store.enterSelectionMode(job.id)
                                    },
                                ),
                            headlineContent = {
                                Row(verticalAlignment = Alignment.CenterVertically) {
                                    if (job.isFolder) {
                                        val expanded by remember(job.id) {
                                            derivedStateOf { store.expandedFolderIds.contains(job.id) }
                                        }
                                        IconButton(
                                            onClick = { store.toggleExpanded(job.id) },
                                            modifier = Modifier.size(32.dp),
                                        ) {
                                            Icon(
                                                if (expanded) Icons.Filled.KeyboardArrowDown
                                                else Icons.AutoMirrored.Filled.KeyboardArrowRight,
                                                contentDescription = if (expanded) "Collapse folder" else "Expand folder",
                                            )
                                        }
                                    }
                                    Text(
                                        if (depth == 0) job.name else job.name.substringAfterLast('/'),
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        modifier = Modifier.weight(1f),
                                    )
                                }
                            },
                            // Null, not an empty lambda: ListItem reserves the
                            // second line whenever a supporting slot exists, so a
                            // row with nothing to say would stay 72dp tall with a
                            // blank line. Null collapses it to the one-line row.
                            supportingContent = subtitle.takeIf { it.isNotEmpty() }?.let { line ->
                                {
                                    Text(
                                        line,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            },
                            leadingContent = {
                                // M3 pattern: in selection mode the leading
                                // slot becomes a checkbox on EVERY row.
                                if (store.selectionMode) {
                                    Checkbox(
                                        checked = inSelection,
                                        onCheckedChange = { store.toggleInSelection(job.id) },
                                    )
                                } else {
                                    JobIcon(job, Modifier.size(24.dp))
                                }
                            },
                            trailingContent = {
                                // Snapshot percent before the branch: this
                                // content lambda can run after a later batch
                                // sets job.percent to null.
                                val pct = job.percent
                                when {
                                    job.isRunning && pct == null -> CircularProgressIndicator(Modifier.size(18.dp))
                                    job.isRunning && pct != null && !subtitle.contains("%") -> Text(
                                        "${pct.toInt()}%",
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                    job.isError -> Icon(
                                        Icons.Filled.Error,
                                        contentDescription = "Error",
                                        tint = MaterialTheme.colorScheme.error,
                                        modifier = Modifier.size(20.dp),
                                    )
                                    // Folders put their file count where files
                                    // show their size: the row stays a single
                                    // line with a right-hand badge.
                                    job.isFolder -> Text(
                                        if (folderFileCount == 1) "1 file" else "$folderFileCount files",
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                    job.sizeString.isNotEmpty() -> Text(
                                        job.sizeString,
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            },
                            colors = ListItemDefaults.colors(
                                containerColor = Color.Transparent,
                                headlineColor = if (isSelected) MaterialTheme.colorScheme.onSecondaryContainer
                                    else MaterialTheme.colorScheme.onSurface,
                                supportingColor = if (job.isError) MaterialTheme.colorScheme.error
                                    else if (isSelected) MaterialTheme.colorScheme.onSecondaryContainer
                                    else MaterialTheme.colorScheme.onSurfaceVariant,
                                leadingIconColor = if (isSelected) MaterialTheme.colorScheme.onSecondaryContainer
                                    else MaterialTheme.colorScheme.onSurfaceVariant,
                                trailingIconColor = if (isSelected) MaterialTheme.colorScheme.onSecondaryContainer
                                    else MaterialTheme.colorScheme.onSurfaceVariant,
                            ),
                        )
                    }
                    HorizontalDivider(
                        color = MaterialTheme.colorScheme.outlineVariant,
                        modifier = Modifier.padding(
                            start = (72 + 24 * depth).dp, end = 16.dp,
                        ),
                    )
                }
            }
        }
    }
}
