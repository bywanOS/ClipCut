// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.clipcut.editor.ui.editor

import android.graphics.Bitmap
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.unit.dp
import app.clipcut.editor.ui.components.AccentButton
import app.clipcut.editor.ui.components.GhostButton
import app.clipcut.editor.ui.components.PanelLabel
import app.clipcut.editor.ui.components.ToolPanel
import app.clipcut.editor.ui.icons.ClipCutIcons
import app.clipcut.editor.ui.theme.ClipCutColors
import app.clipcut.editor.ui.theme.Radii
import app.clipcut.editor.ui.theme.Spacing

/**
 * The cover (`setCover`): the frame under the playhead, a picture from the
 * phone, or back to a frame early in the edit. What the projects screen's
 * card and the timeline's cover square show.
 */
@Composable
fun CoverPanel(
    cover: Bitmap?,
    named: Boolean,
    onFrame: () -> Unit,
    onPicture: () -> Unit,
    onReset: () -> Unit,
    onClose: () -> Unit,
) {
    ToolPanel("Cover", onClose = onClose, onConfirm = onClose) {
        Row(horizontalArrangement = Arrangement.spacedBy(Spacing.md), verticalAlignment = Alignment.CenterVertically) {
            Box(
                Modifier.size(72.dp).clip(RoundedCornerShape(Radii.sm)).background(ClipCutColors.raised),
                contentAlignment = Alignment.Center,
            ) {
                val image = remember(cover) { cover?.asImageBitmap() }
                if (image != null) {
                    Image(image, contentDescription = "The cover", contentScale = ContentScale.Crop, modifier = Modifier.fillMaxSize())
                }
            }
            Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(Spacing.sm)) {
                PanelLabel(if (named) "Shown on the project's card." else "A frame early in the edit, until you choose one.")
                Row(horizontalArrangement = Arrangement.spacedBy(Spacing.sm)) {
                    AccentButton("This frame", onFrame, icon = ClipCutIcons.Frame)
                    GhostButton("From photos", onPicture, icon = ClipCutIcons.Image)
                }
                if (named) GhostButton("Use the edit's", onReset, icon = ClipCutIcons.Reset)
            }
        }
    }
}
