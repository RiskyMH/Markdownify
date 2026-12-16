package com.riskymh.markdownify

import androidx.compose.material3.Icon
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier

@Composable
fun JobIcon(job: Job, modifier: Modifier = Modifier, contentDescription: String? = null) {
    Icon(job.icon, contentDescription = contentDescription, modifier = modifier)
}
