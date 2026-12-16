package com.riskymh.markdownify

import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material3.Card
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

/** Phase-driven label for the one-job case; percent only where it exists. */
private fun singleJobLabel(job: Job, percent: Float?): String {
    val phase = CoreBatch.phaseLabel(job.phase)
    val pct = percent?.let { " ${it.toInt()}%" } ?: ""
    if (job.isRunning) {
        if (phase.isNotEmpty()) return phase + pct
        if (job.isAudio || job.isVideo) return "Transcribing$pct"
        if (percent != null) return "Converting$pct"
    }
    if (phase.isNotEmpty()) return phase
    // No placeholder: when the core supplied no label, show nothing.
    return job.status
}

/** Floating aggregate progress pill over the detail. */
@Composable
fun ProgressPill(store: JobStore, modifier: Modifier = Modifier) {
    val jobs = store.detailJobs
    val active = jobs.filter { it.isRunning || it.isPaused || it.pendingStart }
    if (active.isEmpty()) return
    val running = jobs.count { it.isRunning }
    val paused = jobs.count { it.isPaused && !it.isRunning }
    val pending = jobs.count { it.pendingStart }
    val doneCount = jobs.size - active.size
    val overallPercent: Float? = run {
        var sum = 0f
        for (job in jobs) {
            if (job.isRunning || job.isPaused || job.pendingStart) {
                sum += job.percent ?: return@run null
            } else {
                sum += 100f
            }
        }
        sum / jobs.size
    }
    val single = jobs.singleOrNull()
    // Snapshot percent into an immutable local before building the label
    // (same deferred-execution hazard as LoadingIndicator's progress lambda).
    val singlePercent = single?.percent
    val label = when {
        single != null && single.isPaused ->
            if (single.isCheckpointable) "Paused" else "Stopped"
        single != null -> singleJobLabel(single, singlePercent)
        paused > 0 && running == 0 -> "$paused paused · $doneCount/${jobs.size} done"
        overallPercent != null -> "${overallPercent.toInt()}% overall · $doneCount/${jobs.size} done"
        else -> listOfNotNull(
            if (running > 0) "$running converting" else null,
            if (paused > 0) "$paused paused" else null,
            if (pending > 0) "$pending queued" else null,
        ).joinToString(" · ") + " · $doneCount/${jobs.size} done"
    }
    Card(
        modifier,
        shape = MaterialTheme.shapes.extraLarge,
        colors = androidx.compose.material3.CardDefaults.cardColors(
            containerColor = MaterialTheme.colorScheme.surfaceContainerHigh,
        ),
        elevation = androidx.compose.material3.CardDefaults.cardElevation(defaultElevation = 3.dp),
    ) {
        Row(
            Modifier.padding(start = 16.dp, end = 8.dp, top = 4.dp, bottom = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (label.isNotEmpty()) {
                Text(label, style = MaterialTheme.typography.labelMedium, maxLines = 1)
            }
            // Honest-percent rule: determinate only when an overall
            // percent exists, indeterminate otherwise.
            val overallPct = overallPercent
            if (overallPct != null) {
                LinearProgressIndicator(
                    progress = { (overallPct / 100f).coerceIn(0f, 1f) },
                    modifier = Modifier.width(88.dp).padding(horizontal = 12.dp),
                )
            } else {
                LinearProgressIndicator(
                    modifier = Modifier.width(88.dp).padding(horizontal = 12.dp),
                )
            }
            IconButton(onClick = {
                if (single != null) {
                    store.togglePause(single)
                } else if (running > 0) {
                    for (job in jobs.filter { it.isRunning }) store.togglePause(job)
                } else {
                    for (job in jobs.filter { it.isPaused }) store.togglePause(job)
                }
            }) {
                Icon(
                    if (running > 0) Icons.Filled.Pause else Icons.Filled.PlayArrow,
                    contentDescription = if (running > 0) "Pause all" else "Resume all",
                )
            }
        }
    }
}
