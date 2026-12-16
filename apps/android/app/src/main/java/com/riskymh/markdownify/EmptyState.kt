package com.riskymh.markdownify

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.FolderOpen
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Box
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp

/**
 * Tap + long-press via combinedClickable: the long press fires as soon as
 * the platform recognizes it (finger still down), not on release, and the
 * standard touch-slop/cancel handling comes from the foundation detector.
 */
@OptIn(ExperimentalFoundationApi::class)
internal fun Modifier.tapOrLongPress(onTap: () -> Unit, onLongPress: () -> Unit): Modifier =
    combinedClickable(onClick = onTap, onLongClick = onLongPress)

/** M3 empty-state pattern: large thin outline icon (no filled
 *  container), semibold headline, grey supporting copy, one tonal
 *  primary action. */
@Composable
fun EmptyState(
    title: String,
    description: String,
    modifier: Modifier = Modifier,
    icon: ImageVector = Icons.Outlined.FolderOpen,
    primaryLabel: String? = null,
    onPrimary: (() -> Unit)? = null,
    // Long-press sibling action (folder tree picker on the Add button,
    // mirroring the FAB). Null = no long action.
    onLongPrimary: (() -> Unit)? = null,
) {
    Column(
        modifier.fillMaxWidth().padding(horizontal = 24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(
            icon,
            contentDescription = null,
            tint = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.size(64.dp),
        )
        Text(
            title,
            style = MaterialTheme.typography.headlineSmall.copy(fontWeight = FontWeight.SemiBold),
            textAlign = TextAlign.Center,
            modifier = Modifier.padding(top = 20.dp),
        )
        Text(
            description,
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
            modifier = Modifier.widthIn(max = 320.dp).padding(top = 8.dp),
        )
        if (primaryLabel != null && onPrimary != null) {
            // Filled primary: this surface has no other filled action.
            // Surface + one combinedClickable detector (same pattern as
            // the FAB): a Button plus an outer pointerInput detector
            // double-fires. Tap = primary, long-press = onLongPrimary
            // (folder tree).
            val haptic = androidx.compose.ui.platform.LocalHapticFeedback.current
            androidx.compose.material3.Surface(
                shape = MaterialTheme.shapes.extraLarge,
                color = MaterialTheme.colorScheme.primary,
                contentColor = MaterialTheme.colorScheme.onPrimary,
                modifier = Modifier.padding(top = 24.dp),
            ) {
                Box(
                    Modifier.tapOrLongPress(
                        onTap = onPrimary,
                        onLongPress = {
                            val handler = onLongPrimary
                            if (handler != null) {
                                haptic.performHapticFeedback(
                                    androidx.compose.ui.hapticfeedback.HapticFeedbackType.LongPress,
                                )
                                handler.invoke()
                            }
                        },
                    ).padding(horizontal = 24.dp, vertical = 10.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(primaryLabel, style = MaterialTheme.typography.labelLarge)
                }
            }
        }
    }
}
