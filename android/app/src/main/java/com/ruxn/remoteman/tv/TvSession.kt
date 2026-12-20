package com.ruxn.remoteman.tv

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.wrapContentHeight
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.tv.material3.Border
import androidx.tv.material3.Button
import androidx.tv.material3.ButtonDefaults
import androidx.tv.material3.Icon
import androidx.tv.material3.OutlinedButton
import androidx.tv.material3.OutlinedButtonDefaults
import androidx.tv.material3.Text
import com.ruxn.remoteman.AppModel
import com.ruxn.remoteman.LocalRmPalette
import com.ruxn.remoteman.Phase
import com.ruxn.remoteman.Picture
import com.ruxn.remoteman.RemotemanMark
import com.ruxn.remoteman.StatsHudCard

/**
 * The session on a TV: the picture full screen; the remote's Back (or controller Start+Select)
 * opens a floating dark-glass pill at the bottom matching the macOS/Linux viewer bar.
 */
@Composable
fun TvSession(model: AppModel) {
    val session = model.session
    Box(Modifier.fillMaxSize().background(Color.Black)) {
        Picture(model)
        when (val p = session.phase) {
            is Phase.Connecting -> Panel { Connecting(model, p) }
            is Phase.SecondFactor -> Panel { SecondFactor(model, p.left) }
            is Phase.Ended -> Panel { Ended(model, p) }
            Phase.Streaming -> Overlay(model)
            Phase.Idle -> {}
        }
    }
}

@Composable
private fun Panel(content: @Composable () -> Unit) {
    val p = LocalRmPalette.current
    Box(
        Modifier
            .fillMaxSize()
            .background(Brush.verticalGradient(listOf(p.accentBg.copy(alpha = 0.22f), p.base, p.mantle)))
            .padding(horizontal = 48.dp, vertical = 27.dp),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            Modifier
                .widthIn(max = 780.dp)
                .fillMaxWidth()
                .clip(RoundedCornerShape(28.dp))
                .background(p.card)
                .border(1.dp, p.border, RoundedCornerShape(28.dp))
                .padding(28.dp),
        ) { content() }
    }
}

@Composable
private fun Connecting(model: AppModel, st: Phase.Connecting) {
    val p = LocalRmPalette.current
    val c = model.session.computer
    val name = c?.name?.takeIf { it != c.address } ?: "the computer"
    val placement = c?.placement ?: model.prefs.placement
    val focus = rememberInitialFocus()

    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(28.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(3f), verticalArrangement = Arrangement.spacedBy(16.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                RemotemanMark(size = 36.dp)
                Column {
                    Text(
                        if (st.code != null) "Pairing with $name" else "Connecting to $name",
                        fontSize = 22.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = p.text,
                    )
                    Text(c?.address ?: "Local network", fontSize = 13.sp, color = p.muted)
                }
            }
            Step(st.stage >= 2, st.stage < 2, "Reaching $name at ${c?.address ?: "its address"}")
            Step(st.stage >= 2, st.stage == 1, if (c?.paired == false) "Verifying key · first connection pairs" else "Verifying its key")
            Step(false, st.stage >= 2, placement.becomes("TV"))
            OutlinedButton(onClick = { model.leaveSession() }, modifier = Modifier.focusRequester(focus)) { Text("Cancel") }
        }

        st.code?.let { code ->
            Column(
                Modifier
                    .weight(2f)
                    .clip(RoundedCornerShape(20.dp))
                    .background(p.well)
                    .border(1.dp, p.border, RoundedCornerShape(20.dp))
                    .padding(24.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text("PAIRING CODE", fontSize = 11.sp, letterSpacing = 1.6.sp, color = p.muted)
                Text(code, color = p.text, fontFamily = FontFamily.Monospace, fontWeight = FontWeight.Bold, fontSize = 40.sp, letterSpacing = 3.sp)
                Text("Confirm on ${name.replaceFirstChar { it.uppercase() }}", fontSize = 12.sp, color = p.muted)
            }
        }
    }
}

@Composable
private fun Step(done: Boolean, current: Boolean, title: String) {
    val p = LocalRmPalette.current
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(14.dp)) {
        Box(Modifier.size(26.dp), contentAlignment = Alignment.Center) {
            when {
                done -> Icon(Icons.Default.CheckCircle, contentDescription = "Done", tint = p.green, modifier = Modifier.size(22.dp))
                current -> CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp, color = p.accent)
                else -> Box(Modifier.size(18.dp).background(p.surface0, CircleShape))
            }
        }
        Text(title, fontSize = 14.sp, color = if (done || current) p.text else p.muted)
    }
}

@Composable
private fun SecondFactor(model: AppModel, left: Int) {
    val p = LocalRmPalette.current
    var code by remember { mutableStateOf("") }
    val send = { if (code.isNotBlank()) model.session.secondFactor(code, true) }
    val focus = rememberInitialFocus()
    Column(verticalArrangement = Arrangement.spacedBy(16.dp)) {
        Text("Code from your authenticator app", fontSize = 22.sp, fontWeight = FontWeight.SemiBold, color = p.text)
        Text(
            if (left >= 0) "That code wasn't right. $left ${if (left == 1) "try" else "tries"} left."
            else "${model.session.computer?.name ?: "The computer"} asks for the code its owner's authenticator app shows.",
            color = if (left >= 0) p.red else p.subtext,
        )
        TvTextField(
            value = code, onValueChange = { code = it.filter(Char::isDigit).take(8) }, label = "Code",
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.NumberPassword, imeAction = ImeAction.Go), onDone = { send() },
            modifier = Modifier.fillMaxWidth().focusRequester(focus),
        )
        Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
            Button(onClick = send, enabled = code.isNotBlank()) { Text("Continue") }
            OutlinedButton(onClick = { model.leaveSession() }) { Text("Cancel") }
        }
    }
}

@Composable
private fun Ended(model: AppModel, end: Phase.Ended) {
    val p = LocalRmPalette.current
    val c = model.session.computer
    val focus = rememberInitialFocus(end)
    Column(verticalArrangement = Arrangement.spacedBy(16.dp)) {
        Text(end.headline, fontSize = 24.sp, fontWeight = FontWeight.SemiBold, color = p.text)
        Text(end.reason, fontSize = 15.sp, color = p.subtext)
        Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
            if (c != null && end.retry) {
                Button(onClick = { if (end.keyChanged) model.pairAgain(c) else model.connect(c) }, modifier = Modifier.focusRequester(focus)) {
                    Text(
                        when {
                            end.keyChanged -> "Forget key and pair again"
                            end.mustPairAgain -> "Pair again"
                            end.leftApp || end.byHost -> "Connect again"
                            else -> "Try again"
                        },
                    )
                }
            }
            if (c != null && end.noAnswer && model.canWake(c)) {
                OutlinedButton(onClick = { model.wake(c) }) { Text("Wake it and connect") }
            }
            OutlinedButton(
                onClick = { model.leaveSession() },
                modifier = if (c == null || !end.retry) Modifier.focusRequester(focus) else Modifier,
            ) { Text("Back to computers") }
        }
    }
}

/** Top-right PC-style structured Stats HUD + bottom floating dark-glass pill opened by Back / Start+Select. */
@Composable
private fun Overlay(model: AppModel) {
    val p = LocalRmPalette.current
    val session = model.session
    Box(Modifier.fillMaxSize().padding(horizontal = 48.dp, vertical = 27.dp)) {
        if (model.prefs.showStats) {
            StatsHudCard(
                snapshot = session.snapshot,
                stream = session.stream,
                compact = false,
                modifier = Modifier.align(Alignment.TopEnd),
            )
        }
        if (model.controls) {
            val focus = rememberInitialFocus()
            val pillShape = RoundedCornerShape(22.dp)
            val btnPad = PaddingValues(horizontal = 14.dp, vertical = 7.dp)
            @Composable
            fun toggleBtn(label: String, active: Boolean, onClick: () -> Unit) {
                OutlinedButton(
                    onClick = onClick,
                    contentPadding = btnPad,
                    colors = OutlinedButtonDefaults.colors(
                        containerColor = if (active) p.glassAccentBg else p.glassTile,
                        contentColor = if (active) p.glassAccent else p.glassText,
                        focusedContainerColor = p.surface1,
                        focusedContentColor = p.glassText,
                    ),
                    border = OutlinedButtonDefaults.border(
                        border = Border(BorderStroke(1.dp, if (active) p.glassAccent else Color(0x22FFFFFF)), shape = CircleShape),
                        focusedBorder = Border(BorderStroke(2.dp, p.accent), shape = CircleShape),
                    ),
                ) { Text(label, fontSize = 13.sp, maxLines = 1) }
            }
            Row(
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .wrapContentHeight()
                    .clip(pillShape)
                    .background(p.glassBg)
                    .border(1.dp, p.glassBorder, pillShape)
                    .padding(horizontal = 14.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                // Live host indicator matching docs/mac-session-pill.png
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    modifier = Modifier.widthIn(max = 170.dp).padding(start = 4.dp, end = 4.dp),
                ) {
                    Box(Modifier.size(8.dp).clip(CircleShape).background(p.glassGreen))
                    Column {
                        Text(
                            session.computer?.name ?: "Connected",
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = p.glassText,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        if (session.stream.isNotEmpty()) {
                            Text(session.stream, fontSize = 10.sp, color = p.glassMuted, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        }
                    }
                }

                Box(Modifier.width(1.dp).height(24.dp).background(Color(0x24FFFFFF)))

                Button(
                    onClick = { model.controls = false },
                    modifier = Modifier.focusRequester(focus),
                    contentPadding = btnPad,
                    colors = ButtonDefaults.colors(
                        containerColor = p.accent,
                        contentColor = p.onAccent,
                        focusedContainerColor = p.accent,
                        focusedContentColor = p.onAccent,
                    ),
                ) { Text("Resume", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, maxLines = 1) }

                if (session.soundOffered) {
                    toggleBtn(if (model.prefs.sound) "Sound" else "Muted", model.prefs.sound) { model.sound(!model.prefs.sound) }
                }
                if (session.configureOffered) {
                    toggleBtn("Gaming", session.gamingOn) { model.gamingMode(!session.gamingOn) }
                }
                toggleBtn("Capture", model.prefs.pointerCapture) { model.pointerCapture(!model.prefs.pointerCapture) }
                toggleBtn("Stats", model.prefs.showStats) { model.prefs.showStats(!model.prefs.showStats) }
                val codecShort = when (model.prefs.codec) {
                    com.ruxn.remoteman.CodecChoice.Auto -> "Auto"
                    com.ruxn.remoteman.CodecChoice.Hevc -> "HEVC"
                    com.ruxn.remoteman.CodecChoice.Av1 -> "AV1"
                }
                toggleBtn(codecShort, false) { model.codec(model.prefs.codec.next()) }

                Box(Modifier.width(1.dp).height(24.dp).background(Color(0x24FFFFFF)))

                Button(
                    onClick = { model.leaveSession() },
                    contentPadding = btnPad,
                    colors = ButtonDefaults.colors(
                        containerColor = p.glassRedBg,
                        contentColor = p.glassRed,
                        focusedContainerColor = p.glassRed,
                        focusedContentColor = Color(0xFF050507),
                    ),
                ) { Text("Disconnect", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, maxLines = 1) }
            }
        }
    }
}
