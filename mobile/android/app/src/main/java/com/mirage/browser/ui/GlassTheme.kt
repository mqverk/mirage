package com.mirage.browser.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp

/** Obsidian / Midnight glass palette. */
object Glass {
    val Obsidian = Color(0xFF07080C)
    val Midnight = Color(0xFF0E1118)
    val Surface = Color(0xFF141822)
    val Rim = Color(0x33FFFFFF)
    val InnerGlow = Color(0x14FFFFFF)
    val TextPrimary = Color(0xFFE8ECF4)
    val TextSecondary = Color(0xFF9AA3B2)

    val ContainerDefault = Color(0xFF8AB4F8)
    val ContainerWork = Color(0xFFF8C46A)
    val ContainerDev = Color(0xFF7AE0C0)
    val ContainerStealth = Color(0xFFC08AF8)

    val LightSurface = Color(0xFFF3F5FA)
    val LightTextPrimary = Color(0xFF10131A)

    /** Ambient tint derived from the page's dominant colour. */
    fun ambient(dominant: Color, alpha: Float = 0.10f): Color =
        dominant.copy(alpha = alpha)

    fun containerColor(containerId: Long): Color = when (containerId % 4L) {
        1L -> ContainerDefault
        2L -> ContainerWork
        3L -> ContainerDev
        else -> ContainerStealth
    }
}

private val DarkScheme = darkColorScheme(
    primary = Glass.ContainerDefault,
    onPrimary = Glass.Obsidian,
    background = Glass.Obsidian,
    onBackground = Glass.TextPrimary,
    surface = Glass.Surface,
    onSurface = Glass.TextPrimary,
    surfaceVariant = Glass.Midnight,
    onSurfaceVariant = Glass.TextSecondary,
)

private val LightScheme = lightColorScheme(
    primary = Glass.ContainerDefault,
    onPrimary = Color.White,
    background = Glass.LightSurface,
    onBackground = Glass.LightTextPrimary,
    surface = Color.White,
    onSurface = Glass.LightTextPrimary,
)

private val MirageTypography = Typography(
    titleLarge = TextStyle(fontSize = 20.sp, fontWeight = FontWeight.SemiBold),
    bodyMedium = TextStyle(fontSize = 14.sp),
    labelSmall = TextStyle(fontSize = 11.sp, fontWeight = FontWeight.Medium),
)

@Composable
fun MirageTheme(dark: Boolean = true, content: @Composable () -> Unit) {
    MaterialTheme(
        colorScheme = if (dark) DarkScheme else LightScheme,
        typography = MirageTypography,
        content = content,
    )
}
