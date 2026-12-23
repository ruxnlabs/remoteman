package com.ruxn.remoteman

import android.content.Context
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

/** The display this device asks for: its own screen's size, or one of these. */
enum class Resolution(val key: String, val title: String, val width: Int, val height: Int) {
    Screen("screen", "This screen's own", 0, 0),
    P720("720p", "1280 × 720", 1280, 720),
    P1080("1080p", "1920 × 1080", 1920, 1080),
    P1440("1440p", "2560 × 1440", 2560, 1440),
    P2160("2160p", "3840 × 2160", 3840, 2160);

    companion object {
        fun fromKey(k: String?) = entries.firstOrNull { it.key == k } ?: Screen
    }
}

/** How finger touches control the computer on phones and tablets (defaults to Trackpad, matching iOS). */
enum class TouchMode(val key: String, val title: String, val detail: String) {
    Trackpad("trackpad", "Trackpad", "Drag to move the cursor, tap to click, two fingers to scroll or right-click."),
    Direct("direct", "Direct touch", "Taps and drags touch the computer's screen where your finger lands.");

    companion object {
        fun fromKey(k: String?) = entries.firstOrNull { it.key == k } ?: Trackpad
    }
}

/** Preferred video codec advertised to the host (10-bit preferred with 8-bit hardware fallback). */
enum class CodecChoice(val key: String, val title: String, val detail: String) {
    Auto("auto", "Automatic", "Prefer AV1 when available, otherwise HEVC (10-bit with 8-bit fallback)."),
    Hevc("hevc", "HEVC", "Prefer HEVC (H.265) hardware decode."),
    Av1("av1", "AV1", "Prefer AV1 hardware decode.");

    fun next(): CodecChoice = entries[(ordinal + 1) % entries.size]

    companion object {
        fun fromKey(k: String?) = entries.firstOrNull { it.key == k } ?: Auto
    }
}

/** App appearance matching desktop remoteman (defaults to OLED Dark). */
enum class ThemeChoice(val key: String, val title: String) {
    Dark("dark", "OLED Dark"),
    Light("light", "Light"),
    System("system", "Follow system");

    companion object {
        fun fromKey(k: String?) = entries.firstOrNull { it.key == k } ?: Dark
    }
}

/** Primary accent color matching `crates/remoteman-ui/src/theme.rs`. */
enum class AccentChoice(val key: String, val title: String) {
    Blue("blue", "Blue"),
    Mauve("mauve", "Mauve"),
    Lavender("lavender", "Lavender");

    companion object {
        fun fromKey(k: String?) = entries.firstOrNull { it.key == k } ?: Blue
    }
}

/** 0 is the screen's own rate. */
val refreshChoices = listOf(0, 30, 60, 90, 120, 144)

fun refreshTitle(hz: Int) = if (hz == 0) "This screen's own" else "$hz Hz"

/** The viewer's settings, kept on the device. */
class Prefs(context: Context) {
    private val p = context.getSharedPreferences("viewer", Context.MODE_PRIVATE)

    var placement by mutableStateOf(Placement.fromKey(p.getString("placement", null)) ?: Placement.Mirror)
        private set
    var resolution by mutableStateOf(Resolution.fromKey(p.getString("resolution", null)))
        private set
    var refresh by mutableStateOf(p.getInt("refresh", 0))
        private set
    var showStats by mutableStateOf(p.getBoolean("stats", false))
        private set
    /**
     * The computer's sound plays here. Off until chosen, as on the other viewers: turning it on
     * moves the computer's sound away from its own speakers.
     */
    var sound by mutableStateOf(p.getBoolean("sound", false))
        private set
    var touchMode by mutableStateOf(TouchMode.fromKey(p.getString("touch_mode", null)))
        private set
    var codec by mutableStateOf(CodecChoice.fromKey(p.getString("codec", null)))
        private set
    var pointerCapture by mutableStateOf(p.getBoolean("pointer_capture", false))
        private set
    var gamingMode by mutableStateOf(p.getBoolean("gaming_mode", false))
        private set
    var rumble by mutableStateOf(p.getBoolean("rumble", true))
        private set
    var theme by mutableStateOf(ThemeChoice.fromKey(p.getString("theme", null)))
        private set
    var accent by mutableStateOf(AccentChoice.fromKey(p.getString("accent", null)))
        private set
    var relayAddr by mutableStateOf(p.getString("relay_addr", "").orEmpty())
        private set
    var relayTls by mutableStateOf(p.getString("relay_tls", "").orEmpty())
        private set
    var relayTlsFp by mutableStateOf(p.getString("relay_tls_fp", "").orEmpty())
        private set
    var relayToken by mutableStateOf(p.getString("relay_token", "").orEmpty())
        private set

    val relayConfig: RelayConfig
        get() = RelayConfig(relayAddr, relayTls, relayTlsFp, relayToken).normalized()

    fun placement(v: Placement) { placement = v; p.edit().putString("placement", v.key).apply() }
    fun resolution(v: Resolution) { resolution = v; p.edit().putString("resolution", v.key).apply() }
    fun refresh(v: Int) { refresh = v; p.edit().putInt("refresh", v).apply() }
    fun showStats(v: Boolean) { showStats = v; p.edit().putBoolean("stats", v).apply() }
    fun sound(v: Boolean) { sound = v; p.edit().putBoolean("sound", v).apply() }
    fun touchMode(v: TouchMode) { touchMode = v; p.edit().putString("touch_mode", v.key).apply() }
    fun codec(v: CodecChoice) { codec = v; p.edit().putString("codec", v.key).apply() }
    fun pointerCapture(v: Boolean) { pointerCapture = v; p.edit().putBoolean("pointer_capture", v).apply() }
    fun gamingMode(v: Boolean) { gamingMode = v; p.edit().putBoolean("gaming_mode", v).apply() }
    fun rumble(v: Boolean) { rumble = v; p.edit().putBoolean("rumble", v).apply() }
    fun theme(v: ThemeChoice) { theme = v; p.edit().putString("theme", v.key).apply() }
    fun accent(v: AccentChoice) { accent = v; p.edit().putString("accent", v.key).apply() }
    fun relay(cfg: RelayConfig) {
        val c = cfg.normalized()
        relayAddr = c.addr; relayTls = c.tlsAddr.orEmpty(); relayTlsFp = c.tlsCertFp.orEmpty(); relayToken = c.token.orEmpty()
        p.edit()
            .putString("relay_addr", relayAddr)
            .putString("relay_tls", relayTls)
            .putString("relay_tls_fp", relayTlsFp)
            .putString("relay_token", relayToken)
            .apply()
    }
}

/** "0.1.28", from the package. */
@androidx.compose.runtime.Composable
fun appVersion(): String {
    val ctx = androidx.compose.ui.platform.LocalContext.current
    return runCatching { ctx.packageManager.getPackageInfo(ctx.packageName, 0).versionName }.getOrNull() ?: ""
}

/**
 * The fastest this screen refreshes at its current size. `Display.refreshRate` is the rate it
 * runs at this moment, which on a phone that lowers it to save power can be 60 on a 120 Hz
 * panel: asked for that, the computer sends 60 and the surface is held there.
 */
fun topRefreshRate(display: android.view.Display?): Float {
    val d = display ?: return 60f
    val now = d.mode
    val same = d.supportedModes.filter { it.physicalWidth == now.physicalWidth && it.physicalHeight == now.physicalHeight }
    return same.maxOfOrNull { it.refreshRate } ?: d.refreshRate
}
