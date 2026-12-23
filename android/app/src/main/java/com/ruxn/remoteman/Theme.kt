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
 * Color tokens matched to `crates/remoteman-ui/src/theme.rs` (the shared PC GPUI interface):
 * deep OLED dark (`#09090c` canvas, `#111116` cards, 10% hairline borders), crisp light
 * (`#eff1f5` canvas, `#ffffff` cards), and Blue / Mauve / Lavender accents.
 */
@Immutable
data class RmPalette(
    val isDark: Boolean,
    val mantle: Color,
    val base: Color,
    val card: Color,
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
    val amber: Color,
    val amberBg: Color,
    val red: Color,
    val redBg: Color,
    val well: Color,
) {
    /** Always-dark translucent glass used for overlays floating over the remote picture. */
    val glassBg: Color get() = Color(0xD80E0E13)
    val glassTile: Color get() = Color(0x16FFFFFF)
    val glassBorder: Color get() = Color(0x28FFFFFF)
    val glassText: Color get() = Color(0xFFF2F4F8)
    val glassMuted: Color get() = Color(0xFF9095A5)
    val glassGreen: Color get() = Color(0xFFA6E3A1)
    val glassRed: Color get() = Color(0xFFF38BA8)
    val glassRedBg: Color get() = Color(0x2EF38BA8)
    val glassRedBorder: Color get() = Color(0x52F38BA8)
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
        mantle = Color(0xFF050507),
        base = Color(0xFF09090C),
        card = Color(0xFF111116),
        surface0 = Color(0xFF191920),
        surface1 = Color(0xFF24242E),
        border = Color(0x1AFFFFFF),
        borderStrong = Color(0x2EFFFFFF),
        text = Color(0xFFF2F4F8),
        subtext = Color(0xFFC8CCD8),
        muted = Color(0xFF9095A5),
        accent = ac,
        accentBg = ac.copy(alpha = 0.18f),
        onAccent = Color(0xFF050507),
        green = Color(0xFFA6E3A1),
        greenBg = Color(0x29A6E3A1),
        amber = Color(0xFFF9E2AF),
        amberBg = Color(0x29F9E2AF),
        red = Color(0xFFF38BA8),
        redBg = Color(0x2EF38BA8),
        well = Color(0xD9050507),
    )
} else {
    val ac = when (accent) {
        AccentChoice.Blue -> Color(0xFF1E66F5)
        AccentChoice.Mauve -> Color(0xFF8839EF)
        AccentChoice.Lavender -> Color(0xFF7287FD)
    }
    RmPalette(
        isDark = false,
        mantle = Color(0xFFE6E9EF),
        base = Color(0xFFEFF1F5),
        card = Color(0xFFFFFFFF),
        surface0 = Color(0xFFDCE0E8),
        surface1 = Color(0xFFCCD0DA),
        border = Color(0x1A000000),
        borderStrong = Color(0x2E000000),
        text = Color(0xFF1C1F2E),
        subtext = Color(0xFF4C4F69),
        muted = Color(0xFF6C6F85),
        accent = ac,
        accentBg = ac.copy(alpha = 0.13f),
        onAccent = Color(0xFFFFFFFF),
        green = Color(0xFF2C8A2E),
        greenBg = Color(0x2440A02B),
        amber = Color(0xFFB86E00),
        amberBg = Color(0x24DF8E1D),
        red = Color(0xFFD20F39),
        redBg = Color(0x1FD20F39),
        well = Color(0xFFE6E9EF),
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

/** OS-tinted header gradient for computer preview cards (matches desktop/Windows artboards). */
fun osPreviewBrush(os: String?): Brush = when (os?.lowercase()) {
    "windows" -> Brush.linearGradient(listOf(Color(0xFF122244), Color(0xFF1D3566)))
    "macos" -> Brush.linearGradient(listOf(Color(0xFF221A3A), Color(0xFF342654)))
    "linux" -> Brush.linearGradient(listOf(Color(0xFF122A2A), Color(0xFF1D423E)))
    else -> Brush.linearGradient(listOf(Color(0xFF191C26), Color(0xFF252A38)))
}

/** Compact live / asleep / offline status pill. */
@Composable
fun StatusPill(online: Boolean, canWake: Boolean = false) {
    val p = LocalRmPalette.current
    val (bg, fg, label) = when {
        online -> Triple(Color(0x36A6E3A1), Color(0xFFA6E3A1), "Online")
        canWake -> Triple(Color(0x36F9E2AF), Color(0xFFF9E2AF), "Asleep")
        else -> Triple(Color(0x70050507), Color(0xFFC8CCD8), "Saved")
    }
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
        modifier = Modifier
            .clip(CircleShape)
            .background(bg)
            .padding(horizontal = 8.dp, vertical = 3.dp),
    ) {
        Box(Modifier.size(6.dp).clip(CircleShape).background(if (online || canWake) fg else p.muted))
        Text(label, fontSize = 11.sp, fontWeight = FontWeight.Medium, color = fg)
    }
}

/** OS chip shown inside the preview banner of a computer card. */
@Composable
fun OsChip(label: String) {
    Box(
        Modifier
            .clip(CircleShape)
            .background(Color(0x94050507))
            .border(1.dp, Color(0x1FFFFFFF), CircleShape)
            .padding(horizontal = 9.dp, vertical = 3.dp),
    ) {
        Text(label, fontSize = 11.sp, fontWeight = FontWeight.Medium, color = Color(0xFFF2F4F8))
    }
}

/**
 * Structured 3-column statistics HUD matching the Linux/macOS/Windows viewer overlay
 * (`docs/linux-session-pill.png`): uppercase micro-labels + tabular monospace metrics.
 */
@Composable
fun StatsHudCard(snapshot: StatsSnapshot, stream: String, compact: Boolean, modifier: Modifier = Modifier) {
    val p = LocalRmPalette.current
    Column(
        modifier
            .widthIn(min = if (compact) 216.dp else 284.dp, max = if (compact) 276.dp else 336.dp)
            .clip(RoundedCornerShape(14.dp))
            .background(p.glassBg)
            .border(1.dp, p.glassBorder, RoundedCornerShape(14.dp))
            .padding(if (compact) 10.dp else 13.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            HudMetric("FPS", snapshot.fpsLabel, p.glassText, Modifier.weight(1f))
            HudMetric("PICTURE AGE", snapshot.ageLabel, p.glassGreen, Modifier.weight(1f))
            HudMetric("ROUND TRIP", snapshot.rttLabel, p.glassText, Modifier.weight(1f))
        }
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            HudMetric("BITRATE", snapshot.bitrateLabel, p.glassText, Modifier.weight(1f))
            HudMetric("LOST / DROP", "${snapshot.lost} / ${snapshot.dropped}", if (snapshot.lost > 0 || snapshot.dropped > 0) Color(0xFFF9E2AF) else p.glassText, Modifier.weight(1f))
            HudMetric("SOUND BUF", snapshot.soundLabel, p.glassText, Modifier.weight(1f))
        }
        if (snapshot.hasWanTelemetry) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                HudMetric("P95 / JIT", snapshot.wanP95JitterLabel, p.glassText, Modifier.weight(1f))
                val recColor = if (snapshot.wanRepaired + snapshot.wanNackRepaired + snapshot.wanReorderSaved > 0L) p.glassGreen else p.glassText
                HudMetric("FEC / OOO", snapshot.wanRecoveryLabel, recColor, Modifier.weight(1f))
                val thirdLabel = if (snapshot.wanFreezeMs > 0L) "FREEZE" else "EST BW"
                val thirdVal = if (snapshot.wanFreezeMs > 0L) snapshot.wanFreezeLabel else snapshot.wanEstBpsLabel
                val thirdColor = if (snapshot.wanFreezeMs > 0L) Color(0xFFF9E2AF) else p.glassText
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
                    color = Color(0xFFC8CCD8),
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
                            .padding(horizontal = 6.dp, vertical = 2.dp),
                    ) {
                        Text(
                            "GAME",
                            fontSize = 9.sp,
                            fontWeight = FontWeight.Bold,
                            fontFamily = FontFamily.Monospace,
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
    Column(modifier) {
        Text(label, fontSize = 9.sp, letterSpacing = 0.6.sp, color = Color(0xFF9095A5), maxLines = 1)
        Spacer(Modifier.height(1.dp))
        Text(value, fontSize = 12.sp, fontWeight = FontWeight.SemiBold, fontFamily = FontFamily.Monospace, color = valueColor, maxLines = 1)
    }
}
