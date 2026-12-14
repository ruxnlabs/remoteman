package com.ruxn.remoteman.phone

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.runtime.Composable
import com.ruxn.remoteman.AppModel
import com.ruxn.remoteman.RmTheme
import com.ruxn.remoteman.Screen
import com.ruxn.remoteman.ThemeChoice

/**
 * Phones and tablets: PC-matched OLED Dark / Crisp Light design system ([RmTheme]) with Blue,
 * Mauve, or Lavender accents.
 */
@Composable
fun PhoneApp(model: AppModel) {
    val systemDark = isSystemInDarkTheme()
    val dark = when (model.prefs.theme) {
        ThemeChoice.Dark -> true
        ThemeChoice.Light -> false
        ThemeChoice.System -> systemDark
    }
    RmTheme(dark = dark, accent = model.prefs.accent) {
        BackHandler(enabled = model.stack.size > 1) { model.back() }
        when (val s = model.screen) {
            Screen.Computers -> ComputersScreen(model)
            Screen.Add -> AddScreen(model)
            is Screen.Computer -> ComputerScreen(model, s.id)
            Screen.Settings -> SettingsScreen(model)
            Screen.Scan -> ScanScreen(model)
            Screen.Session -> RmTheme(dark = true, accent = model.prefs.accent) {
                PhoneSession(model)
            }
        }
    }
}
