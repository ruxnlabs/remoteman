package com.ruxn.remoteman.phone

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.ruxn.remoteman.AppModel
import com.ruxn.remoteman.LocalRmPalette
import com.ruxn.remoteman.Phase
import com.ruxn.remoteman.RemotemanMark
import com.ruxn.remoteman.StatsHudCard
import com.ruxn.remoteman.TouchMode

/** Connecting, pairing, the second factor, the picture with thumb-reachable controls, and the end. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun PhoneSession(model: AppModel) {
    val session = model.session
    val ime = WindowInsets.isImeVisible
    var imeSeen by remember { mutableStateOf(false) }
    LaunchedEffect(ime) {
        if (ime) imeSeen = true else if (imeSeen) { imeSeen = false; model.keyboard = false }
    }
    // If the phone rotated while connecting, reconcile once streaming starts.
    LaunchedEffect(session.phase) {
        if (session.phase == Phase.Streaming) model.scheduleScreenChanged()
    }
    Box(Modifier.fillMaxSize().background(Color.Black)) {
        com.ruxn.remoteman.Picture(model)
        when (val p = session.phase) {
            is Phase.Connecting -> Backdrop { Connecting(model, p) }
            is Phase.SecondFactor -> Backdrop { SecondFactor(model, p.left) }
            is Phase.Ended -> Backdrop { Ended(model, p) }
            Phase.Streaming -> Controls(model)
            Phase.Idle -> Backdrop {
                Box(Modifier.fillMaxWidth().padding(24.dp), contentAlignment = Alignment.Center) {
                    CircularProgressIndicator(Modifier.size(36.dp), color = LocalRmPalette.current.accent)
                }
            }
        }
    }
}

/** The OLED dark ground the getting-in states sit on, over the (not yet shown) picture. */
@Composable
private fun Backdrop(content: @Composable () -> Unit) {
    val p = LocalRmPalette.current
    Box(
        Modifier
            .fillMaxSize()
            .background(Brush.verticalGradient(listOf(p.accentBg.copy(alpha = 0.25f), p.base, p.mantle)))
            .safeDrawingPadding()
            .imePadding(),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            Modifier
                .padding(20.dp)
                .widthIn(max = 460.dp)
                .fillMaxWidth()
                .clip(RoundedCornerShape(18.dp))
                .background(p.card)
                .border(1.dp, p.border, RoundedCornerShape(18.dp))
                .verticalScroll(rememberScrollState())
                .padding(22.dp),
            verticalArrangement = Arrangement.spacedBy(18.dp),
        ) { content() }
    }
}

@Composable
private fun Connecting(model: AppModel, st: Phase.Connecting) {
    val p = LocalRmPalette.current
    val c = model.session.computer
    val name = c?.name?.takeIf { it != c.address } ?: "the computer"
    val device = model.session.deviceKind
    val placement = c?.placement ?: model.prefs.placement

    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        RemotemanMark(size = 36.dp)
        Column {
            Text(
                if (st.code != null) "Pairing with $name" else "Connecting to $name",
                fontSize = 18.sp,
                fontWeight = FontWeight.SemiBold,
                color = p.text,
            )
            Text(
                c?.address ?: "Reaching your session",
                fontSize = 12.sp,
                color = p.muted,
            )
        }
    }

    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Step(if (st.stage >= 2) StepState.Done else StepState.Current, "Reaching $name", "At ${c?.address ?: "its address"}")
        Step(
            when { st.stage >= 2 -> StepState.Done; st.stage == 1 -> StepState.Current; else -> StepState.Pending },
            "Verifying its key",
            if (c?.paired == false) "First connection pairs this $device" else null,
        )
        Step(if (st.stage >= 2) StepState.Current else StepState.Pending, placement.becomes(device), null)
    }

    st.code?.let { code -> PairingCode(code, name) }

    OutlinedButton(
        onClick = { model.leaveSession() },
        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
        shape = CircleShape,
    ) { Text("Cancel") }
}

@Composable
private fun PairingCode(code: String, name: String) {
    val p = LocalRmPalette.current
    Column(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(18.dp))
            .background(p.well)
            .border(1.dp, p.border, RoundedCornerShape(18.dp))
            .padding(vertical = 16.dp, horizontal = 12.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Text("Pairing code", fontSize = 12.sp, fontWeight = FontWeight.Medium, color = p.muted)
        Text(
            code,
            color = p.text,
            fontFamily = FontFamily.Monospace,
            fontWeight = FontWeight.Bold,
            fontSize = 36.sp,
            letterSpacing = 3.sp,
            modifier = Modifier.semantics { contentDescription = "Pairing code $code" },
        )
        Text(
            "Check that ${name.replaceFirstChar { it.uppercase() }} shows the same code and confirm there.",
            fontSize = 12.sp,
            color = p.muted,
            textAlign = TextAlign.Center,
        )
    }
}

private enum class StepState { Done, Current, Pending }

@Composable
private fun Step(state: StepState, title: String, sub: String?) {
    val p = LocalRmPalette.current
    Row(horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
        Box(Modifier.size(24.dp), contentAlignment = Alignment.Center) {
            when (state) {
                StepState.Done -> Icon(Icons.Default.CheckCircle, contentDescription = "Done", tint = p.green, modifier = Modifier.size(20.dp))
                StepState.Current -> CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp, color = p.accent)
                StepState.Pending -> Box(Modifier.size(16.dp).background(p.surface0, CircleShape))
            }
        }
        Column {
            Text(title, fontSize = 14.sp, fontWeight = FontWeight.Medium, color = if (state == StepState.Pending) p.muted else p.text)
            sub?.let { Text(it, fontSize = 12.sp, color = p.muted) }
        }
    }
}

@Composable
private fun SecondFactor(model: AppModel, left: Int) {
    val p = LocalRmPalette.current
    val name = model.session.computer?.name ?: "The computer"
    var code by remember { mutableStateOf("") }
    var remember by remember { mutableStateOf(true) }
    val send = { if (code.isNotBlank()) model.session.secondFactor(code, remember) }

    Text("Authenticator code", fontSize = 20.sp, fontWeight = FontWeight.SemiBold, color = p.text)
    Text(
        if (left >= 0) "That code wasn't right. $left ${if (left == 1) "try" else "tries"} left."
        else "$name asks for the six-digit code its owner's authenticator app shows.",
        fontSize = 13.sp,
        color = if (left >= 0) p.red else p.subtext,
    )
    OutlinedTextField(
        value = code,
        onValueChange = { code = it.filter(Char::isDigit).take(8) },
        label = { Text("Code") },
        singleLine = true,
        shape = RoundedCornerShape(14.dp),
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.NumberPassword, imeAction = ImeAction.Go),
        keyboardActions = KeyboardActions(onGo = { send() }),
        modifier = Modifier.fillMaxWidth(),
    )
    Row(verticalAlignment = Alignment.CenterVertically) {
        Checkbox(checked = remember, onCheckedChange = { remember = it })
        Text("Don't ask on this ${model.session.deviceKind} for a while", fontSize = 13.sp, color = p.text)
    }
    Button(
        onClick = send,
        enabled = code.isNotBlank(),
        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
        shape = CircleShape,
        colors = ButtonDefaults.buttonColors(containerColor = p.accent, contentColor = p.onAccent),
    ) { Text("Continue", fontWeight = FontWeight.SemiBold) }
    OutlinedButton(onClick = { model.leaveSession() }, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp), shape = CircleShape) { Text("Cancel") }
}

@Composable
private fun Ended(model: AppModel, end: Phase.Ended) {
    val p = LocalRmPalette.current
    val c = model.session.computer
    Text(end.headline, fontSize = 20.sp, fontWeight = FontWeight.SemiBold, color = p.text)
    Text(end.reason, fontSize = 13.sp, color = p.subtext)
    if (c != null && end.retry) {
        Button(
            onClick = { if (end.keyChanged) model.pairAgain(c) else model.connect(c) },
            modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
            shape = CircleShape,
            colors = ButtonDefaults.buttonColors(containerColor = p.accent, contentColor = p.onAccent),
        ) {
            Text(
                when {
                    end.keyChanged -> "Forget key and pair again"
                    end.mustPairAgain -> "Pair again"
                    end.leftApp || end.byHost -> "Connect again"
                    else -> "Try again"
                },
                fontWeight = FontWeight.SemiBold,
            )
        }
    }
    if (c != null && end.noAnswer && model.canWake(c)) {
        OutlinedButton(onClick = { model.wake(c) }, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp), shape = CircleShape) {
            Text("Wake it and connect")
        }
    }
    OutlinedButton(onClick = { model.leaveSession() }, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp), shape = CircleShape) {
        Text("Back to computers")
    }
}

/**
 * Over the live picture:
 * - Top-left: structured 3-column [StatsHudCard] when enabled.
 * - Top-right: compact translucent pill to open/hide controls (also opened by Back).
 * - Bottom: thumb-reachable dark-glass sheet matching iOS (2×3 action tiles + modifier key strip).
 */
@Composable
private fun Controls(model: AppModel) {
    val p = LocalRmPalette.current
    val session = model.session
    val trackpadOn = model.prefs.touchMode == TouchMode.Trackpad

    BoxWithConstraints(Modifier.fillMaxSize().safeDrawingPadding().padding(horizontal = 12.dp, vertical = 8.dp)) {
        val shortScreen = maxHeight < 540.dp
        // Structured PC-style Stats HUD (top-left); tuck away while the bottom sheet is open on
        // short landscape phones so the two overlays never collide.
        if (model.prefs.showStats && !(shortScreen && model.controls)) {
            StatsHudCard(
                snapshot = session.snapshot,
                stream = session.stream,
                compact = true,
                modifier = Modifier.align(Alignment.TopStart),
            )
        }

        // Compact translucent trigger pill (top-right, clear of punch-hole camera)
        Box(
            Modifier
                .align(Alignment.TopEnd)
                .heightIn(min = 48.dp)
                .clip(CircleShape)
                .clickable { model.controls = !model.controls }
                .semantics { contentDescription = "Session controls" },
            contentAlignment = Alignment.Center,
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(7.dp),
                modifier = Modifier
                    .clip(CircleShape)
                    .background(p.glassBg)
                    .border(1.dp, p.glassBorder, CircleShape)
                    .padding(horizontal = 12.dp, vertical = 7.dp),
            ) {
                Box(Modifier.size(7.dp).clip(CircleShape).background(p.glassGreen))
                Text(
                    if (model.controls) "Hide" else (session.computer?.name ?: "Controls"),
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    color = p.glassText,
                    maxLines = 1,
                )
            }
        }

        // Thumb-reachable dark-glass bottom sheet (matching iOS SessionScreen)
        AnimatedVisibility(
            visible = model.controls,
            enter = fadeIn() + slideInVertically { it / 2 },
            exit = fadeOut() + slideOutVertically { it / 2 },
            modifier = Modifier.align(Alignment.BottomCenter),
        ) {
            Column(
                Modifier
                    .widthIn(max = 500.dp)
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(18.dp))
                    .background(p.glassBg)
                    .border(1.dp, p.glassBorder, RoundedCornerShape(18.dp))
                    .padding(horizontal = 16.dp, vertical = 14.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                // Sheet grabber
                Box(
                    Modifier
                        .align(Alignment.CenterHorizontally)
                        .width(36.dp)
                        .height(4.dp)
                        .clip(CircleShape)
                        .background(Color(0x55FFFFFF)),
                )

                // Header row: host name + stream info + Disconnect pill + Close circle
                Row(
                    Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Column(Modifier.weight(1f).padding(end = 6.dp)) {
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(7.dp)) {
                            Box(Modifier.size(8.dp).clip(CircleShape).background(p.glassGreen))
                            Text(
                                session.computer?.name ?: "Connected",
                                fontSize = 15.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = p.glassText,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        if (session.stream.isNotEmpty()) {
                            Text(
                                session.stream,
                                fontSize = 11.sp,
                                color = p.glassMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }

                    Box(
                        Modifier
                            .heightIn(min = 48.dp)
                            .clip(CircleShape)
                            .clickable { model.leaveSession() },
                        contentAlignment = Alignment.Center,
                    ) {
                        Box(
                            Modifier
                                .clip(CircleShape)
                                .background(p.glassRedBg)
                                .border(1.dp, p.glassRedBorder, CircleShape)
                                .padding(horizontal = 14.dp, vertical = 7.dp),
                        ) {
                            Text("Disconnect", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = p.glassRed)
                        }
                    }

                    Box(
                        Modifier
                            .size(48.dp)
                            .clip(CircleShape)
                            .clickable { model.controls = false },
                        contentAlignment = Alignment.Center,
                    ) {
                        Box(
                            Modifier
                                .size(34.dp)
                                .clip(CircleShape)
                                .background(p.glassTile),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(Icons.Default.Close, contentDescription = "Hide controls", tint = p.glassText, modifier = Modifier.size(16.dp))
                        }
                    }
                }

                // 2x3 glass action tile grid
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    GlassTile(
                        title = "Keyboard",
                        subtitle = if (model.keyboard) "Shown" else "Type",
                        active = model.keyboard,
                        modifier = Modifier.weight(1f),
                        onClick = { model.keyboard = !model.keyboard; model.controls = false },
                    )
                    GlassTile(
                        title = if (trackpadOn) "Trackpad" else "Direct",
                        subtitle = "Touch mode",
                        active = trackpadOn,
                        modifier = Modifier.weight(1f),
                        onClick = { model.touchMode(if (trackpadOn) TouchMode.Direct else TouchMode.Trackpad) },
                    )
                    GlassTile(
                        title = "Sound",
                        subtitle = if (!session.soundOffered) "Unavailable" else if (model.prefs.sound) "On" else "Off",
                        active = session.soundOffered && model.prefs.sound,
                        enabled = session.soundOffered,
                        modifier = Modifier.weight(1f),
                        onClick = { model.sound(!model.prefs.sound) },
                    )
                }
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    GlassTile(
                        title = "Relative mouse",
                        subtitle = if (model.prefs.pointerCapture) "On" else "Off",
                        active = model.prefs.pointerCapture,
                        modifier = Modifier.weight(1f),
                        onClick = { model.pointerCapture(!model.prefs.pointerCapture) },
                    )
                    GlassTile(
                        title = "Show stats",
                        subtitle = if (model.prefs.showStats) "On" else "Off",
                        active = model.prefs.showStats,
                        modifier = Modifier.weight(1f),
                        onClick = { model.prefs.showStats(!model.prefs.showStats) },
                    )
                    GlassTile(
                        title = model.prefs.codec.title,
                        subtitle = "Codec",
                        active = false,
                        modifier = Modifier.weight(1f),
                        onClick = { model.codec(model.prefs.codec.next()) },
                    )
                }

                // Live Gaming Mode 2.0 toggle bar (AV1 / 8-bit SDR / WAN cap & 1080p downscale)
                val gamingEnabled = session.configureOffered
                val gamingActive = gamingEnabled && session.gamingOn
                Row(
                    Modifier
                        .fillMaxWidth()
                        .heightIn(min = 48.dp)
                        .clip(RoundedCornerShape(14.dp))
                        .background(
                            when {
                                !gamingEnabled -> Color(0x0BFFFFFF)
                                gamingActive -> p.glassAccentBg
                                else -> p.glassTile
                            },
                        )
                        .border(
                            1.dp,
                            if (gamingActive) p.glassAccent else Color(0x14FFFFFF),
                            RoundedCornerShape(14.dp),
                        )
                        .clickable(enabled = gamingEnabled) { model.gamingMode(!gamingActive) }
                        .padding(horizontal = 13.dp, vertical = 9.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(Modifier.weight(1f)) {
                        Text(
                            "Gaming Mode",
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = when {
                                !gamingEnabled -> p.glassMuted.copy(alpha = 0.55f)
                                gamingActive -> p.glassAccent
                                else -> p.glassText
                            },
                            maxLines = 1,
                        )
                        Text(
                            if (!gamingEnabled) "Unavailable on this host" else "AV1 · 8-bit SDR · WAN tuned",
                            fontSize = 10.sp,
                            color = if (gamingActive) p.glassAccent.copy(alpha = 0.85f) else p.glassMuted,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Text(
                        when {
                            !gamingEnabled -> "Off"
                            gamingActive -> "On"
                            else -> "Off"
                        },
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = if (gamingActive) p.glassAccent else p.glassMuted,
                    )
                }

                // Quick desktop modifier/special key strip (matching iOS)
                Row(
                    Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    val keys = listOf(
                        "Esc" to 0x29,
                        "Tab" to 0x2B,
                        "Super" to 0xE3,
                        "Ctrl" to 0xE0,
                        "Alt" to 0xE2,
                        "Shift" to 0xE1,
                    )
                    for ((label, usage) in keys) {
                        Box(
                            Modifier
                                .heightIn(min = 48.dp)
                                .clip(RoundedCornerShape(10.dp))
                                .clickable { model.tapKey(usage) },
                            contentAlignment = Alignment.Center,
                        ) {
                            Box(
                                Modifier
                                    .clip(RoundedCornerShape(10.dp))
                                    .background(p.glassTile)
                                    .border(1.dp, Color(0x16FFFFFF), RoundedCornerShape(10.dp))
                                    .padding(horizontal = 13.dp, vertical = 7.dp),
                            ) {
                                Text(label, fontSize = 12.sp, fontWeight = FontWeight.Medium, color = p.glassText)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun GlassTile(
    title: String,
    subtitle: String,
    active: Boolean,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    onClick: () -> Unit,
) {
    val p = LocalRmPalette.current
    val shape = RoundedCornerShape(14.dp)
    val bg = when {
        !enabled -> Color(0x0BFFFFFF)
        active -> p.glassAccentBg
        else -> p.glassTile
    }
    val border = if (active && enabled) p.glassAccent else Color(0x14FFFFFF)
    val fg = when {
        !enabled -> p.glassMuted.copy(alpha = 0.55f)
        active -> p.glassAccent
        else -> p.glassText
    }
    Column(
        modifier
            .heightIn(min = 52.dp)
            .clip(shape)
            .background(bg)
            .border(1.dp, border, shape)
            .clickable(enabled = enabled, onClick = onClick)
            .padding(vertical = 10.dp, horizontal = 8.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Text(title, fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = fg, maxLines = 1, overflow = TextOverflow.Ellipsis)
        Spacer(Modifier.height(2.dp))
        Text(subtitle, fontSize = 10.sp, color = if (active && enabled) fg.copy(alpha = 0.85f) else p.glassMuted, maxLines = 1)
    }
}
