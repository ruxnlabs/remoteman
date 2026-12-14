package com.ruxn.remoteman.tv

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.unit.dp
import androidx.tv.material3.MaterialTheme
import androidx.tv.material3.Surface
import androidx.tv.material3.SurfaceDefaults
import androidx.tv.material3.darkColorScheme
import com.ruxn.remoteman.AppModel
import com.ruxn.remoteman.LocalRmPalette
import com.ruxn.remoteman.RmTheme
import com.ruxn.remoteman.Screen

/**
 * TVs: Compose for TV in the shared PC-matched OLED Dark palette with user accent, worked with
 * the remote's D-pad or a game controller. Every screen puts focus somewhere when it opens
 * (Compose focuses nothing by itself), and Back goes back.
 */
@Composable
fun TvApp(model: AppModel) {
    RmTheme(dark = true, accent = model.prefs.accent) {
        val p = LocalRmPalette.current
        val tvColors = darkColorScheme(
            primary = p.accent,
            onPrimary = p.onAccent,
            primaryContainer = p.accentBg,
            onPrimaryContainer = p.accent,
            secondary = p.accent,
            onSecondary = p.onAccent,
            secondaryContainer = p.surface0,
            onSecondaryContainer = p.text,
            background = p.base,
            onBackground = p.text,
            surface = p.card,
            onSurface = p.text,
            surfaceVariant = p.surface0,
            onSurfaceVariant = p.muted,
            border = p.border,
            borderVariant = p.borderStrong,
            error = p.red,
            onError = p.onAccent,
        )
        MaterialTheme(colorScheme = tvColors) {
            BackHandler(enabled = model.stack.size > 1) { model.back() }
            val s = model.screen
            if (s == Screen.Session) {
                TvSession(model)
            } else {
                // TV overscan: keep 48 by 27 dp clear of the screen's edges.
                Surface(Modifier.fillMaxSize(), colors = SurfaceDefaults.colors(containerColor = p.base)) {
                    Box(
                        Modifier
                            .fillMaxSize()
                            .background(Brush.verticalGradient(listOf(p.accentBg.copy(alpha = 0.20f), p.base, p.mantle)))
                            .padding(horizontal = 48.dp, vertical = 27.dp),
                    ) {
                        when (s) {
                            Screen.Computers -> TvComputers(model)
                            Screen.Add, Screen.Scan -> TvAdd(model)
                            is Screen.Computer -> TvComputer(model, s.id)
                            Screen.Settings -> TvSettings(model)
                            Screen.Session -> {}
                        }
                    }
                }
            }
        }
    }
}

/** A FocusRequester that takes focus once its element is on screen. */
@Composable
fun rememberInitialFocus(key: Any? = Unit): FocusRequester {
    val f = remember(key) { FocusRequester() }
    LaunchedEffect(key) { runCatching { f.requestFocus() } }
    return f
}
