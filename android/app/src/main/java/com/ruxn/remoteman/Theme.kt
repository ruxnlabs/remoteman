package com.ruxn.remoteman

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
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
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * Color tokens matched to Guesthouse's neutral-grey Dark and Light palettes:
 * Dark (`#0C0C0E` base, `#1D1D20` cards, `#29292D` float, ink-alpha borders/surfaces),
 * Light (`#F3F4F8` base, `#FFFFFF` cards, `#E2E4EB` float), and Blue / Mauve / Lavender accents.
 */
@Immutable
data class RmPalette(
    val isDark: Boolean,
    val mantle: Color,
    val base: Color,
    val card: Color,
    val float: Color,
    val surface0: Color,
    val surface1: Color,
    val border: Color,
    val borderStrong: Color,
    val text: Color,
    val subtext: Color,
    val muted: Color,
    val accent: Color,
    val accentBg: Color,
    val onAccent: Color,
    val green: Color,
    val greenBg: Color,
    val live: Color,
    val liveBg: Color,
    val amber: Color,
    val amberBg: Color,
    val red: Color,
    val redBg: Color,
    val well: Color,
) {
    /** Always-dark translucent glass used for overlays floating over the remote picture. */
    val glassBg: Color get() = Color(0xDC0E0E11)
    val glassTile: Color get() = Color(0x14FFFFFF)
    val glassBorder: Color get() = Color(0x26FFFFFF)
    val glassText: Color get() = Color(0xFFF4F4F6)
    val glassMuted: Color get() = Color(0xFFA3A3AB)
    val glassGreen: Color get() = Color(0xFFA6E3A1)
    val glassAmber: Color get() = Color(0xFFF9E2AF)
    val glassRed: Color get() = Color(0xFFF58FAB)
    val glassRedBg: Color get() = Color(0x2EF58FAB)
    val glassRedBorder: Color get() = Color(0x52F58FAB)
    val glassAccent: Color get() = if (isDark) accent else Color(0xFF89B4FA)
    val glassAccentBg: Color get() = glassAccent.copy(alpha = 0.20f)
}

fun rmPalette(dark: Boolean, accent: AccentChoice): RmPalette = if (dark) {
    val ac = when (accent) {
        AccentChoice.Blue -> Color(0xFF89B4FA)
        AccentChoice.Mauve -> Color(0xFFCBA6F7)
        AccentChoice.Lavender -> Color(0xFFB4BEFE)
    }
    RmPalette(
        isDark = true,
        mantle = Color(0xFF070709),
        base = Color(0xFF0C0C0E),
        card = Color(0xFF1D1D20),
        float = Color(0xFF29292D),
        surface0 = Color(0x14FFFFFF),
        surface1 = Color(0x26FFFFFF),
        border = Color(0x1AFFFFFF),
        borderStrong = Color(0x2EFFFFFF),
        text = Color(0xFFF4F4F6),
        subtext = Color(0xFFD2D2D7),
        muted = Color(0xFFA3A3AB),
        accent = ac,
        accentBg = ac.copy(alpha = 0.18f),
        onAccent = Color(0xFF08090D),
        green = Color(0xFFA6E3A1),
        greenBg = Color(0x29A6E3A1),
        live = Color(0xFF7FD08A),
        liveBg = Color(0x297FD08A),
        amber = Color(0xFFF9E2AF),
        amberBg = Color(0x29F9E2AF),
        red = Color(0xFFF58FAB),
        redBg = Color(0x2EF58FAB),
        well = Color(0x0FFFFFFF),
    )
} else {
    val ac = when (accent) {
        AccentChoice.Blue -> Color(0xFF1E66F5)
        AccentChoice.Mauve -> Color(0xFF7D33E0)
        AccentChoice.Lavender -> Color(0xFF5566DD)
    }
    RmPalette(
        isDark = false,
        mantle = Color(0xFFEAECF2),
        base = Color(0xFFF3F4F8),
        card = Color(0xFFFFFFFF),
        float = Color(0xFFE2E4EB),
        surface0 = Color(0x14181A28),
        surface1 = Color(0x26181A28),
        border = Color(0x1A181A28),
        borderStrong = Color(0x2E181A28),
        text = Color(0xFF181A28),
        subtext = Color(0xFF40435A),
        muted = Color(0xFF53576E),
        accent = ac,
        accentBg = ac.copy(alpha = 0.13f),
        onAccent = Color(0xFFFFFFFF),
        green = Color(0xFF17652A),
        greenBg = Color(0x1F17652A),
        live = Color(0xFF2FA84F),
        liveBg = Color(0x1F2FA84F),
        amber = Color(0xFF8A5200),
        amberBg = Color(0x1F8A5200),
        red = Color(0xFFB30B2F),
        redBg = Color(0x1AB30B2F),
        well = Color(0x0F181A28),
    )
}

fun RmPalette.toMaterialColorScheme(): ColorScheme = if (isDark) {
    darkColorScheme(
        primary = accent,
        onPrimary = onAccent,
        primaryContainer = accentBg,
        onPrimaryContainer = accent,
        secondary = accent,
        onSecondary = onAccent,
        secondaryContainer = surface0,
        onSecondaryContainer = text,
        background = base,
        onBackground = text,
        surface = base,
        onSurface = text,
        surfaceVariant = card,
        onSurfaceVariant = muted,
        surfaceContainerLowest = mantle,
        surfaceContainerLow = card,
        surfaceContainer = card,
        surfaceContainerHigh = surface0,
        surfaceContainerHighest = surface1,
        outline = borderStrong,
        outlineVariant = border,
        error = red,
        onError = onAccent,
        errorContainer = redBg,
        onErrorContainer = red,
    )
} else {
    lightColorScheme(
        primary = accent,
        onPrimary = onAccent,
        primaryContainer = accentBg,
        onPrimaryContainer = accent,
        secondary = accent,
        onSecondary = onAccent,
        secondaryContainer = surface0,
        onSecondaryContainer = text,
        background = base,
        onBackground = text,
        surface = base,
        onSurface = text,
        surfaceVariant = card,
        onSurfaceVariant = muted,
        surfaceContainerLowest = card,
        surfaceContainerLow = base,
        surfaceContainer = card,
        surfaceContainerHigh = surface0,
        surfaceContainerHighest = surface1,
        outline = borderStrong,
        outlineVariant = border,
        error = red,
        onError = onAccent,
        errorContainer = redBg,
        onErrorContainer = red,
    )
}

val LocalRmPalette = staticCompositionLocalOf { rmPalette(dark = true, accent = AccentChoice.Blue) }

@Composable
fun RmTheme(dark: Boolean, accent: AccentChoice, content: @Composable () -> Unit) {
    val palette = rmPalette(dark, accent)
    CompositionLocalProvider(LocalRmPalette provides palette) {
        MaterialTheme(colorScheme = palette.toMaterialColorScheme(), content = content)
    }
}

/** The remoteman brand mark (#2458F5 rounded square with streaming display lines). */
@Composable
fun RemotemanMark(size: Dp = 28.dp) {
    Box(
        Modifier
            .size(size)
            .clip(RoundedCornerShape(size * 0.28f))
            .background(Color(0xFF2458F5)),
        contentAlignment = Alignment.Center,
    ) {
        Canvas(Modifier.fillMaxSize().padding(size * 0.16f)) {
            val w = this.size.width
            val h = this.size.height
            val stroke = Stroke(width = w * 0.10f, cap = StrokeCap.Round)
            // Display screen
            drawRoundRect(
                color = Color.White,
                topLeft = Offset(w * 0.36f, h * 0.20f),
                size = Size(w * 0.56f, h * 0.44f),
                cornerRadius = CornerRadius(w * 0.09f, w * 0.09f),
                style = stroke,
            )
            // Stand
            drawLine(
                color = Color.White,
                start = Offset(w * 0.54f, h * 0.78f),
                end = Offset(w * 0.74f, h * 0.78f),
                strokeWidth = w * 0.09f,
                cap = StrokeCap.Round,
            )
            // Streaming motion lines
            val lineW = w * 0.085f
            drawLine(Color.White, Offset(w * 0.08f, h * 0.31f), Offset(w * 0.24f, h * 0.31f), lineW, StrokeCap.Round)
            drawLine(Color.White, Offset(w * 0.04f, h * 0.43f), Offset(w * 0.24f, h * 0.43f), lineW, StrokeCap.Round)
            drawLine(Color.White, Offset(w * 0.12f, h * 0.55f), Offset(w * 0.24f, h * 0.55f), lineW, StrokeCap.Round)
        }
    }
}

/** OS-tinted header gradient aligned with Guesthouse card accents softened into rich dark surfaces. */
fun osPreviewBrush(os: String?): Brush = when (os?.lowercase()) {
    // Windows (#1E66F5 softened)
    "windows" -> Brush.linearGradient(listOf(Color(0xFF10192A), Color(0xFF172846)))
    // macOS (#7287FD softened)
    "macos" -> Brush.linearGradient(listOf(Color(0xFF16192B), Color(0xFF232748)))
    // Linux (#FE640B softened)
    "linux" -> Brush.linearGradient(listOf(Color(0xFF231610), Color(0xFF3A2116)))
    // Other (#179299 softened)
    else -> Brush.linearGradient(listOf(Color(0xFF101E20), Color(0xFF172E31)))
}

/** Compact live / asleep / saved status pill using Guesthouse live / amber / neutral tones. */
@Composable
fun StatusPill(online: Boolean, canWake: Boolean = false) {
    val (bg, borderColor, dot, fg, label) = when {
        online -> StatusStyle(Color(0x337FD08A), Color(0x477FD08A), Color(0xFF7FD08A), Color(0xFF7FD08A), "Online")
        canWake -> StatusStyle(Color(0x33F9E2AF), Color(0x47F9E2AF), Color(0xFFF9E2AF), Color(0xFFF9E2AF), "Asleep")
        else -> StatusStyle(Color(0x88070709), Color(0x1AFFFFFF), Color(0xFFA3A3AB), Color(0xFFD2D2D7), "Saved")
    }
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
        modifier = Modifier
            .clip(CircleShape)
            .background(bg)
            .border(1.dp, borderColor, CircleShape)
            .padding(horizontal = 8.dp, vertical = 3.dp),
    ) {
        Box(Modifier.size(6.dp).clip(CircleShape).background(dot))
        Text(label, fontSize = 11.sp, fontWeight = FontWeight.Medium, color = fg)
    }
}

private data class StatusStyle(
    val bg: Color,
    val border: Color,
    val dot: Color,
    val fg: Color,
    val label: String,
)

/** OS chip shown inside the preview banner of a computer card. */
@Composable
fun OsChip(label: String) {
    Box(
        Modifier
            .clip(CircleShape)
            .background(Color(0x88070709))
            .border(1.dp, Color(0x1AFFFFFF), CircleShape)
            .padding(horizontal = 9.dp, vertical = 3.dp),
    ) {
        Text(label, fontSize = 11.sp, fontWeight = FontWeight.Medium, color = Color(0xFFF4F4F6))
    }
}

/**
 * Structured 3-column statistics HUD overlay with clean sentence-case labels
 * and tabular monospace metrics.
 */
@Composable
fun StatsHudCard(snapshot: StatsSnapshot, stream: String, compact: Boolean, modifier: Modifier = Modifier) {
    val p = LocalRmPalette.current
    val shape = RoundedCornerShape(16.dp)
    Column(
        modifier
            .widthIn(min = if (compact) 216.dp else 284.dp, max = if (compact) 276.dp else 336.dp)
            .clip(shape)
            .background(p.glassBg)
            .border(1.dp, p.glassBorder, shape)
            .padding(if (compact) 10.dp else 13.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            HudMetric("FPS", snapshot.fpsLabel, p.glassText, Modifier.weight(1f))
            HudMetric("Age", snapshot.ageLabel, p.glassGreen, Modifier.weight(1f))
            HudMetric("Round trip", snapshot.rttLabel, p.glassText, Modifier.weight(1f))
        }
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            HudMetric("Bitrate", snapshot.bitrateLabel, p.glassText, Modifier.weight(1f))
            HudMetric(
                "Lost / Drop",
                "${snapshot.lost} / ${snapshot.dropped}",
                if (snapshot.lost > 0 || snapshot.dropped > 0) p.glassAmber else p.glassText,
                Modifier.weight(1f),
            )
            HudMetric("Sound", snapshot.soundLabel, p.glassText, Modifier.weight(1f))
        }
        if (snapshot.hasWanTelemetry) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                HudMetric("P95 / Jitter", snapshot.wanP95JitterLabel, p.glassText, Modifier.weight(1f))
                val recColor = if (snapshot.wanRepaired + snapshot.wanNackRepaired + snapshot.wanReorderSaved > 0L) p.glassGreen else p.glassText
                HudMetric("FEC / OOO", snapshot.wanRecoveryLabel, recColor, Modifier.weight(1f))
                val thirdLabel = if (snapshot.wanFreezeMs > 0L) "Freeze" else "Est. BW"
                val thirdVal = if (snapshot.wanFreezeMs > 0L) snapshot.wanFreezeLabel else snapshot.wanEstBpsLabel
                val thirdColor = if (snapshot.wanFreezeMs > 0L) p.glassAmber else p.glassText
                HudMetric(thirdLabel, thirdVal, thirdColor, Modifier.weight(1f))
            }
        }
        if (stream.isNotEmpty() || snapshot.gamingActive || snapshot.connectionPath.isRelayed) {
            Box(Modifier.fillMaxWidth().height(1.dp).background(Color(0x1AFFFFFF)))
            Row(
                Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                val footerText = if (snapshot.connectionPath.isRelayed) {
                    if (stream.isNotEmpty()) "${snapshot.connectionPath.label} · $stream" else snapshot.connectionPath.label
                } else {
                    stream
                }
                Text(
                    footerText,
                    fontSize = 10.sp,
                    fontFamily = FontFamily.Monospace,
                    color = Color(0xFFD2D2D7),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (snapshot.gamingActive) {
                    Box(
                        Modifier
                            .clip(CircleShape)
                            .background(p.glassAccentBg)
                            .border(1.dp, p.glassAccent, CircleShape)
                            .padding(horizontal = 7.dp, vertical = 2.dp),
                    ) {
                        Text(
                            "Gaming",
                            fontSize = 10.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = p.glassAccent,
                            maxLines = 1,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun HudMetric(label: String, value: String, valueColor: Color, modifier: Modifier) {
    val p = LocalRmPalette.current
    Column(modifier) {
        Text(label, fontSize = 10.sp, fontWeight = FontWeight.Medium, color = p.glassMuted, maxLines = 1)
        Spacer(Modifier.height(1.dp))
        Text(value, fontSize = 12.sp, fontWeight = FontWeight.SemiBold, fontFamily = FontFamily.Monospace, color = valueColor, maxLines = 1)
    }
}
