package io.rustlink.android.ui

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

object RustLinkColors {
    val BgApp = Color(0xFF0B0C10)
    val BgCard = Color(0xFF16171C)
    val BgCardSecondary = Color(0xFF1C1E24)
    val BorderSubtle = Color(0x18FFFFFF)
    val Accent = Color(0xFF2563EB)
    val AccentCyan = Color(0xFF00E5FF)
    val Success = Color(0xFF10B981)
    val Warning = Color(0xFFF59E0B)
    val Danger = Color(0xFFEF4444)
    val TextPrimary = Color(0xFFFFFFFF)
    val TextSecondary = Color(0xFFCBD5E1)
    val TextMuted = Color(0xFF64748B)
}

private val DarkScheme = darkColorScheme(
    primary = RustLinkColors.Accent,
    secondary = RustLinkColors.AccentCyan,
    background = RustLinkColors.BgApp,
    surface = RustLinkColors.BgCard,
    onPrimary = Color.White,
    onBackground = RustLinkColors.TextPrimary,
    onSurface = RustLinkColors.TextPrimary,
    error = RustLinkColors.Danger,
)

@Composable
fun RustLinkTheme(content: @Composable () -> Unit) {
    MaterialTheme(
        colorScheme = DarkScheme,
        content = content,
    )
}
