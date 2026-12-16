package com.riskymh.markdownify

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExperimentalMaterial3ExpressiveApi
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

@OptIn(ExperimentalMaterial3Api::class, ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun DetailPane(
    store: JobStore,
    onOpen: () -> Unit,
    modifier: Modifier = Modifier,
    onOpenFolder: () -> Unit = {},
) {
    val detailJobs = store.detailJobs
    // Surface ladder: pane at surfaceContainerLow, preview cards one step
    // up at surfaceContainer. The editor plane is flush — preview text sits
    // directly on the pane background, with no card or border around it.
    // 16dp horizontal padding matches the iOS detail insets.
    Column(
        modifier.fillMaxSize().background(MaterialTheme.colorScheme.surfaceContainerLow)
            .padding(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 8.dp),
    ) {
        if (detailJobs.isEmpty()) {
            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                EmptyState(
                    title = "No file selected",
                    description = "Open a file to convert it to Markdown.",
                    primaryLabel = "Open Files…",
                    onPrimary = onOpen,
                    onLongPrimary = onOpenFolder,
                )
            }
        } else {
            // One top row: filename + caption subtitle and the
            // Save/Copy/Share/Reflow/Inspector actions live in the app
            // bar (see MarkdownifyApp); the body starts with content.
            // Pause/Cancel below stays body-only (running jobs only).
            val primary = detailJobs.singleOrNull()
            if (primary != null && (primary.isRunning || primary.isPaused)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    TextButton(onClick = { store.togglePause(primary) }) {
                        Icon(
                            if (primary.isRunning) Icons.Filled.Pause else Icons.Filled.PlayArrow,
                            contentDescription = null,
                        )
                        Spacer(Modifier.width(8.dp))
                        Text(
                            when {
                                primary.isRunning -> if (primary.isCheckpointable) "Pause" else "Stop"
                                primary.isPaused -> if (primary.isCheckpointable) "Resume" else "Restart"
                                else -> "Pause"
                            },
                        )
                    }
                    if (primary.isRunning) {
                        TextButton(onClick = { store.cancelJob(primary) }) {
                            Icon(Icons.Filled.Refresh, contentDescription = null)
                            Spacer(Modifier.width(8.dp))
                            Text("Cancel")
                        }
                    }
                }
            }
            Spacer(Modifier.height(16.dp))

            if (detailJobs.size == 1) {
                val job = detailJobs.first()
                // Preview viewport fills the remaining pane height down to
                // the bottom system inset. Bottom content padding only
                // while the progress pill is visible (same predicate as
                // ProgressPill), so short files end flush above the nav bar
                // with just the system inset + 8dp pane padding.
                val pillVisible = detailJobs.any { it.isRunning || it.isPaused || it.pendingStart }
                Column(
                    Modifier.fillMaxWidth().weight(1f)
                        .verticalScroll(rememberScrollState())
                        .padding(bottom = if (pillVisible) 56.dp else 0.dp),
                ) {
                    if (job.output.isEmpty()) {
                        val live = CoreBatch.phaseLabel(job.phase).ifEmpty { "Converting" }
                        Text(
                            if (job.isRunning) "$live…" else "",
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    } else {
                        MarkdownPreview(
                            text = job.output,
                            isPlainTextSource = job.isPlainTextSource,
                            isStreaming = job.isRunning,
                        )
                    }
                }
                if (job.isError) {
                    HorizontalDivider(Modifier.padding(top = 8.dp))
                    Text(
                        job.statusDetail.ifEmpty { job.status },
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error,
                        maxLines = 3,
                        modifier = Modifier.padding(vertical = 6.dp),
                    )
                }
            } else if (detailJobs.size > 8) {
                // macOS parity: many files -> summary view instead of stacked
                // previews. Lazy so a folder's thousands of children are not
                // all composed. Copy/Save still act on the whole selection.
                LazyColumn(Modifier.weight(1f)) {
                    item {
                        Text(
                            "${detailJobs.size} files selected.",
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            modifier = Modifier.padding(bottom = 8.dp),
                        )
                    }
                    items(detailJobs, key = { it.id }) { job ->
                        SelectionSummaryRow(job)
                    }
                }
            } else {
                // 2–8 selected: same compact file rows as the >8 summary,
                // not full previews. One sizing for every multi-selection.
                Column(Modifier.weight(1f).verticalScroll(rememberScrollState())) {
                    detailJobs.forEachIndexed { index, job ->
                        SelectionSummaryRow(job)
                        if (index < detailJobs.lastIndex) {
                            HorizontalDivider(Modifier.padding(horizontal = 8.dp))
                        }
                    }
                }
            }
        }
    }
}

/**
 * Compact file row shared by every multi-selection branch (>8 summary and
 * the 2–8 list): 24dp leading icon, null supporting slot when the subtitle
 * is empty (keeps the one-line height), labelSmall trailing count.
 */
@OptIn(ExperimentalMaterial3Api::class, ExperimentalMaterial3ExpressiveApi::class)
@Composable
private fun SelectionSummaryRow(job: Job) {
    val subtitle = job.subtitle
    ListItem(
        headlineContent = {
            Text(job.name, maxLines = 1, overflow = TextOverflow.Ellipsis)
        },
        supportingContent = subtitle.takeIf { it.isNotEmpty() }?.let { line ->
            {
                Text(
                    line,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    color = if (job.isError) MaterialTheme.colorScheme.error
                        else MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        },
        leadingContent = { JobIcon(job, Modifier.size(24.dp)) },
        trailingContent = {
            Text(
                "${job.output.length} characters",
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
            )
        },
        colors = ListItemDefaults.colors(containerColor = Color.Transparent),
    )
}
