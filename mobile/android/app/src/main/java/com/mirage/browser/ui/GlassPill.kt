package com.mirage.browser.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * The thumb-first floating bottom glass pill.
 *
 * Gestures:
 *  - horizontal drag left/right  -> previous / next tab
 *  - vertical drag up            -> raise the tab & container grid
 *  - tap the shield dot          -> raise the privacy sheet
 */
@Composable
fun GlassPill(
    address: String,
    loading: Boolean,
    progress: Float,
    torOn: Boolean,
    blockedCount: Int,
    containerColor: Color,
    onAddressChange: (String) -> Unit,
    onSubmit: () -> Unit,
    onSwipeTab: (Int) -> Unit,
    onSwipeUp: () -> Unit,
    onShieldTap: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val shape = RoundedCornerShape(28.dp)
    Box(
        modifier = modifier
            .fillMaxWidth()
            .padding(horizontal = 16.dp, vertical = 12.dp)
            .height(56.dp)
            .clip(shape)
            .background(
                Brush.verticalGradient(
                    listOf(
                        Glass.Surface.copy(alpha = 0.82f),
                        Glass.Midnight.copy(alpha = 0.92f),
                    )
                )
            )
            .border(1.dp, Glass.Rim, shape)
            .pointerInput(Unit) {
                detectHorizontalDragGestures { _, dragAmount ->
                    if (dragAmount > 40f) onSwipeTab(-1)
                    if (dragAmount < -40f) onSwipeTab(1)
                }
            }
            .pointerInput(Unit) {
                detectVerticalDragGestures { _, dragAmount ->
                    if (dragAmount < -30f) onSwipeUp()
                }
            },
        contentAlignment = Alignment.CenterStart,
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            // Container identity dot
            Box(
                Modifier
                    .size(10.dp)
                    .clip(CircleShape)
                    .background(containerColor)
            )

            BasicTextField(
                value = address,
                onValueChange = onAddressChange,
                singleLine = true,
                textStyle = TextStyle(color = Glass.TextPrimary, fontSize = 15.sp),
                modifier = Modifier.weight(1f),
                decorationBox = { inner ->
                    if (address.isEmpty()) {
                        Text("Search or enter address", color = Glass.TextSecondary, fontSize = 15.sp)
                    }
                    inner()
                },
            )

            // Shield with blocked count
            Box(
                Modifier
                    .size(30.dp)
                    .clip(CircleShape)
                    .background(Glass.InnerGlow)
                    .pointerInput(Unit) { detectTapGesturesCompat(onShieldTap) },
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = if (blockedCount > 0) "$blockedCount" else "◈",
                    color = if (blockedCount > 0) Glass.ContainerDev else Glass.TextSecondary,
                    fontSize = 11.sp,
                )
            }

            // Tor flag
            Box(
                Modifier
                    .size(30.dp)
                    .clip(CircleShape)
                    .background(if (torOn) Glass.ContainerStealth.copy(alpha = 0.25f) else Glass.InnerGlow),
                contentAlignment = Alignment.Center,
            ) {
                Text(if (torOn) "T" else "–", color = if (torOn) Glass.ContainerStealth else Glass.TextSecondary, fontSize = 12.sp)
            }
        }

        // Thin progress line along the bottom edge of the pill
        if (loading) {
            Box(
                Modifier
                    .align(Alignment.BottomStart)
                    .fillMaxWidth(progress.coerceIn(0f, 1f))
                    .height(2.dp)
                    .background(Glass.ContainerDefault)
            )
        }
    }
}

private suspend fun androidx.compose.ui.input.pointer.PointerInputScope.detectTapGesturesCompat(onTap: () -> Unit) {
    detectTapGestures(onTap = { onTap() })
}
