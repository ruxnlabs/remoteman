package com.ruxn.remoteman.phone

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.ruxn.remoteman.AccentChoice
import com.ruxn.remoteman.AppModel
import com.ruxn.remoteman.CodecChoice
import com.ruxn.remoteman.Decoders
import com.ruxn.remoteman.LocalRmPalette
import com.ruxn.remoteman.Placement
import com.ruxn.remoteman.Resolution
import com.ruxn.remoteman.ThemeChoice
import com.ruxn.remoteman.TouchMode
import com.ruxn.remoteman.appVersion
import com.ruxn.remoteman.refreshChoices
import com.ruxn.remoteman.refreshTitle

@Composable
private fun SettingsPage(model: AppModel, title: String, content: @Composable () -> Unit) {
    val p = LocalRmPalette.current
    Column(
        Modifier
            .fillMaxSize()
            .background(p.base)
            .statusBarsPadding()
            .navigationBarsPadding()
            .imePadding(),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Row(
            Modifier.widthIn(max = 720.dp).fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                Modifier
                    .size(48.dp)
                    .clip(CircleShape)
                    .clickable { model.pop() },
                contentAlignment = Alignment.Center,
            ) {
                Box(
                    Modifier
                        .size(38.dp)
                        .clip(CircleShape)
                        .background(p.card)
                        .border(1.dp, p.border, CircleShape),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back", tint = p.text, modifier = Modifier.size(18.dp))
                }
            }
            Text(title, fontSize = 20.sp, fontWeight = FontWeight.SemiBold, color = p.text)
        }
        Column(
            Modifier
                .widthIn(max = 720.dp)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 4.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            content()
            Spacer(Modifier.height(16.dp))
        }
    }
}

@Composable
private fun SettingsGroup(title: String, footer: String? = null, content: @Composable () -> Unit) {
    val p = LocalRmPalette.current
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(
            title,
            fontSize = 12.sp,
            fontWeight = FontWeight.SemiBold,
            color = p.muted,
            modifier = Modifier.padding(horizontal = 4.dp),
        )
        Column(
            Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(18.dp))
                .background(p.card)
                .border(1.dp, p.border, RoundedCornerShape(18.dp)),
        ) { content() }
        footer?.let {
            Text(it, fontSize = 12.sp, color = p.muted, modifier = Modifier.padding(horizontal = 4.dp))
        }
    }
}

@Composable
private fun GroupDivider() {
    Box(Modifier.fillMaxWidth().height(1.dp).background(LocalRmPalette.current.border))
}

@Composable
private fun SettingsRow(
    title: String,
    subtitle: String? = null,
    onClick: (() -> Unit)? = null,
    trailing: @Composable () -> Unit = {},
) {
    val p = LocalRmPalette.current
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 48.dp)
            .then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier)
            .padding(horizontal = 16.dp, vertical = 9.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Column(Modifier.weight(1f)) {
            Text(title, fontSize = 14.sp, fontWeight = FontWeight.Medium, color = p.text, maxLines = 1)
            subtitle?.let { Text(it, fontSize = 12.sp, color = p.muted, maxLines = 1) }
        }
        trailing()
    }
}

@Composable
private fun <T> SegmentedPillRow(
    title: String,
    value: T,
    choices: List<Pair<T, String>>,
    onChoose: (T) -> Unit,
) {
    val p = LocalRmPalette.current
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 48.dp)
            .padding(start = 16.dp, end = 12.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Text(title, fontSize = 14.sp, fontWeight = FontWeight.Medium, color = p.text, modifier = Modifier.weight(1f))
        Row(
            Modifier
                .clip(CircleShape)
                .background(p.surface0)
                .border(1.dp, p.border, CircleShape)
                .padding(3.dp),
            horizontalArrangement = Arrangement.spacedBy(2.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            choices.forEach { (item, label) ->
                val active = item == value
                Box(
                    Modifier
                        .heightIn(min = 32.dp)
                        .clip(CircleShape)
                        .background(if (active) p.accent else androidx.compose.ui.graphics.Color.Transparent)
                        .clickable { onChoose(item) }
                        .padding(horizontal = 10.dp, vertical = 6.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        label,
                        fontSize = 12.sp,
                        fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                        color = if (active) p.onAccent else p.subtext,
                        maxLines = 1,
                    )
                }
            }
        }
    }
}

@Composable
private fun ValuePill(text: String, tinted: Boolean = false) {
    val p = LocalRmPalette.current
    Box(
        Modifier
            .clip(CircleShape)
            .background(if (tinted) p.accentBg else p.surface0)
            .padding(horizontal = 11.dp, vertical = 5.dp),
    ) {
        Text(text, fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = if (tinted) p.accent else p.subtext)
    }
}

/** A setting with a few choices: its value as a pill; tapping opens the choices dialog. */
@Composable
private fun <T> ChoiceRow(
    title: String,
    subtitle: String? = null,
    value: T,
    choices: List<T>,
    label: (T) -> String,
    detail: (T) -> String? = { null },
    tinted: Boolean = false,
    onChoose: (T) -> Unit,
) {
    val p = LocalRmPalette.current
    var open by remember { mutableStateOf(false) }
    SettingsRow(title = title, subtitle = subtitle, onClick = { open = true }) {
        ValuePill(label(value), tinted = tinted)
    }
    if (open) {
        AlertDialog(
            onDismissRequest = { open = false },
            containerColor = p.card,
            title = { Text(title, color = p.text) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    for (c in choices) {
                        Row(
                            Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(12.dp))
                                .selectable(selected = c == value, role = Role.RadioButton) { onChoose(c); open = false }
                                .padding(horizontal = 8.dp, vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            RadioButton(selected = c == value, onClick = null)
                            Column {
                                Text(label(c), fontSize = 14.sp, fontWeight = FontWeight.Medium, color = p.text)
                                detail(c)?.let { Text(it, fontSize = 12.sp, color = p.muted) }
                            }
                        }
                    }
                }
            },
            confirmButton = { TextButton(onClick = { open = false }) { Text("Cancel", color = p.subtext) } },
        )
    }
}

@Composable
private fun ToggleRow(title: String, subtitle: String, checked: Boolean, onToggle: (Boolean) -> Unit) {
    val p = LocalRmPalette.current
    SettingsRow(title = title, subtitle = subtitle, onClick = { onToggle(!checked) }) {
        Switch(
            checked = checked,
            onCheckedChange = null,
            colors = SwitchDefaults.colors(
                checkedThumbColor = p.onAccent,
                checkedTrackColor = p.accent,
                uncheckedThumbColor = p.subtext,
                uncheckedTrackColor = p.surface1,
                uncheckedBorderColor = p.borderStrong,
            ),
        )
    }
}

/** The viewer's settings. */
@Composable
fun SettingsScreen(model: AppModel) {
    val prefs = model.prefs
    val p = LocalRmPalette.current
    SettingsPage(model, "Settings") {
        SettingsGroup("Appearance", footer = "Applies across remoteman on this ${model.session.deviceKind}.") {
            SegmentedPillRow(
                title = "Theme",
                value = prefs.theme,
                choices = listOf(
                    ThemeChoice.Dark to "Dark",
                    ThemeChoice.Light to "Light",
                    ThemeChoice.System to "System",
                ),
                onChoose = { prefs.theme(it) },
            )
            GroupDivider()
            SegmentedPillRow(
                title = "Accent",
                value = prefs.accent,
                choices = AccentChoice.entries.map { it to it.title },
                onChoose = { prefs.accent(it) },
            )
        }

        SettingsGroup("Session & Picture", footer = "Per-computer placement can be overridden in card settings.") {
            ChoiceRow(
                title = "Display placement",
                subtitle = "How this ${model.session.deviceKind} appears on the computer",
                value = prefs.placement,
                choices = Placement.entries,
                label = { it.title },
                detail = { it.detail },
            ) { prefs.placement(it) }
            GroupDivider()
            ChoiceRow("Resolution", subtitle = "Updates automatically on rotation", value = prefs.resolution, choices = Resolution.entries, label = { it.title }) { prefs.resolution(it) }
            GroupDivider()
            ChoiceRow("Refresh rate", subtitle = "Target frame rate for sessions", value = prefs.refresh, choices = refreshChoices, label = ::refreshTitle) { prefs.refresh(it) }
            GroupDivider()
            ChoiceRow(
                title = "Video codec",
                subtitle = "10-bit hardware preferred, 8-bit fallback",
                value = prefs.codec,
                choices = CodecChoice.entries,
                label = { it.title },
                detail = { it.detail },
                tinted = true,
            ) { model.codec(it) }
            GroupDivider()
            ToggleRow(
                title = "Gaming Mode",
                subtitle = "Low-latency WAN profile and adaptive cap",
                checked = prefs.gamingMode,
                onToggle = { model.gamingMode(it) },
            )
            GroupDivider()
            ToggleRow(
                title = "Play the computer's sound",
                subtitle = "Stream host audio when a session starts",
                checked = prefs.sound,
                onToggle = { model.sound(it) },
            )
            GroupDivider()
            ToggleRow(
                title = "Show stats",
                subtitle = "FPS, latency, bitrate, and buffer HUD",
                checked = prefs.showStats,
                onToggle = { prefs.showStats(it) },
            )
        }

        SettingsGroup("Input") {
            ChoiceRow(
                title = "Touch mode",
                subtitle = "Trackpad moves cursor; Direct taps screen",
                value = prefs.touchMode,
                choices = TouchMode.entries,
                label = { it.title },
                detail = { it.detail },
                tinted = true,
            ) { model.touchMode(it) }
            GroupDivider()
            ToggleRow(
                title = "Mouse pointer capture",
                subtitle = "Relative mouse over QUIC datagrams",
                checked = prefs.pointerCapture,
                onToggle = { model.pointerCapture(it) },
            )
            GroupDivider()
            ToggleRow(
                title = "Controller rumble",
                subtitle = "Dual-motor vibration from the computer",
                checked = prefs.rumble,
                onToggle = { model.rumble(it) },
            )
        }

        SettingsGroup("Network & Relay", footer = "Direct LAN is always tried before the relay.") {
            var rAddr by remember { mutableStateOf(prefs.relayAddr) }
            var rTls by remember { mutableStateOf(prefs.relayTls) }
            var rFp by remember { mutableStateOf(prefs.relayTlsFp) }
            var rTok by remember { mutableStateOf(prefs.relayToken) }
            Column(Modifier.fillMaxWidth().padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                OutlinedTextField(value = rAddr, onValueChange = { rAddr = it }, label = { Text("Relay address") }, placeholder = { Text("host:3478 or tls://host:443") }, singleLine = true, shape = RoundedCornerShape(14.dp), modifier = Modifier.fillMaxWidth())
                OutlinedTextField(value = rTls, onValueChange = { rTls = it }, label = { Text("TLS/TCP 443 fallback (optional)") }, singleLine = true, shape = RoundedCornerShape(14.dp), modifier = Modifier.fillMaxWidth())
                OutlinedTextField(value = rFp, onValueChange = { rFp = it }, label = { Text("TLS cert SHA-256 pin (optional)") }, singleLine = true, shape = RoundedCornerShape(14.dp), modifier = Modifier.fillMaxWidth())
                OutlinedTextField(value = rTok, onValueChange = { rTok = it }, label = { Text("Relay token (optional)") }, singleLine = true, shape = RoundedCornerShape(14.dp), modifier = Modifier.fillMaxWidth())
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                    TextButton(onClick = {
                        rAddr = ""; rTls = ""; rFp = ""; rTok = ""
                        model.relay(com.ruxn.remoteman.RelayConfig())
                    }) { Text("Clear", color = p.subtext) }
                    TextButton(onClick = {
                        model.relay(com.ruxn.remoteman.RelayConfig(rAddr, rTls, rFp, rTok))
                    }) { Text("Save", color = p.accent, fontWeight = FontWeight.SemiBold) }
                }
            }
        }

        SettingsGroup("About") {
            val caps = remember { Decoders.capabilities() }
            Column(Modifier.fillMaxWidth().padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Hardware decoders", fontSize = 14.sp, fontWeight = FontWeight.Medium, color = p.text)
                for (c in caps) {
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                        Text(c.label, fontSize = 12.sp, color = p.subtext)
                        Text(
                            when {
                                c.decoder == null -> "None"
                                c.lowLatency -> "${c.decoder} · LL"
                                else -> c.decoder
                            },
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            color = if (c.decoder != null) p.green else p.muted,
                        )
                    }
                }
            }
            GroupDivider()
            SettingsRow("Version") { Text(appVersion(), fontSize = 13.sp, fontFamily = FontFamily.Monospace, color = p.muted) }
            GroupDivider()
            val uri = androidx.compose.ui.platform.LocalUriHandler.current
            SettingsRow("Privacy policy", subtitle = PRIVACY_URL.removePrefix("https://"), onClick = { openPolicy(uri) })
        }
    }
}

/** remoteman's privacy policy, which Google Play also wants reachable from inside the app. */
const val PRIVACY_URL = "https://remoteman.ruxn.com/privacy/"

/** Open the policy in a browser; a device without one (many TVs) still shows its address. */
fun openPolicy(uri: androidx.compose.ui.platform.UriHandler) {
    try {
        uri.openUri(PRIVACY_URL)
    } catch (_: Exception) {
    }
}

/** One computer's settings: its name, how this device's display sits on it, forgetting it. */
@Composable
fun ComputerScreen(model: AppModel, id: String) {
    val p = LocalRmPalette.current
    val c = model.store.get(id) ?: run { model.pop(); return }
    var forgetting by remember { mutableStateOf(false) }
    var name by remember(id) { mutableStateOf(c.name) }
    var address by remember(id, c.address) { mutableStateOf(c.address) }
    var addressError by remember(id) { mutableStateOf<String?>(null) }
    val saveAddress = {
        addressError = model.store.readdress(c.id, address)
        if (addressError == null) {
            address = model.store.get(c.id)?.address ?: address.trim()
        }
    }

    SettingsPage(model, c.name) {
        SettingsGroup("Connection") {
            Box(Modifier.fillMaxWidth().padding(16.dp)) {
                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it; if (it.isNotBlank()) model.store.update(c.copy(name = it.trim())) },
                    label = { Text("Name") },
                    singleLine = true,
                    shape = RoundedCornerShape(14.dp),
                    keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Words, imeAction = ImeAction.Done),
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            GroupDivider()
            Column(Modifier.fillMaxWidth().padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = address,
                    onValueChange = { address = it; addressError = null },
                    label = { Text("Address") },
                    singleLine = true,
                    shape = RoundedCornerShape(14.dp),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, autoCorrectEnabled = false, imeAction = ImeAction.Done),
                    keyboardActions = KeyboardActions(onDone = { saveAddress() }),
                    isError = addressError != null,
                    modifier = Modifier.fillMaxWidth(),
                )
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                    Text(addressError.orEmpty(), fontSize = 12.sp, color = p.red, modifier = Modifier.weight(1f))
                    TextButton(
                        onClick = saveAddress,
                        enabled = address.isNotBlank() && address.trim() != c.address,
                    ) { Text("Save", fontWeight = FontWeight.SemiBold, color = p.accent) }
                }
            }
            c.os?.let {
                GroupDivider()
                SettingsRow("System") { Text(c.osLine, fontSize = 13.sp, color = p.subtext) }
            }
            GroupDivider()
            SettingsRow("Paired") {
                Text(
                    if (c.paired) "Yes" + (c.usedLine()?.let { " · $it" } ?: "") else "Not yet",
                    fontSize = 13.sp,
                    color = if (c.paired) p.green else p.amber,
                )
            }
        }

        SettingsGroup("On ${c.name}, this ${model.session.deviceKind} is") {
            val choices: List<Placement?> = listOf(null) + Placement.entries
            choices.forEachIndexed { idx, pl ->
                if (idx > 0) GroupDivider()
                Row(
                    Modifier
                        .fillMaxWidth()
                        .selectable(selected = c.placement == pl, role = Role.RadioButton) { model.store.update(c.copy(placement = pl)) }
                        .padding(horizontal = 16.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    RadioButton(selected = c.placement == pl, onClick = null)
                    Column {
                        Text(pl?.title ?: "As in Settings (${model.prefs.placement.title.lowercase()})", fontSize = 14.sp, fontWeight = FontWeight.Medium, color = p.text)
                        pl?.let { Text(it.detail, fontSize = 12.sp, color = p.muted) }
                    }
                }
            }
        }

        SettingsGroup("WAN Relay", footer = "Leave blank to use the global WAN relay setting.") {
            var ovAddr by remember(id) { mutableStateOf(c.relayAddr.orEmpty()) }
            Column(Modifier.fillMaxWidth().padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = ovAddr,
                    onValueChange = {
                        ovAddr = it
                        val t = it.trim()
                        model.store.update(c.copy(relayAddr = t.ifEmpty { null }))
                    },
                    label = { Text("Relay override") },
                    placeholder = { Text("Global relay") },
                    singleLine = true,
                    shape = RoundedCornerShape(14.dp),
                    modifier = Modifier.fillMaxWidth(),
                )
            }
        }

        SettingsGroup("Pairing") {
            val clipboard = androidx.compose.ui.platform.LocalClipboardManager.current
            val fp = c.fingerprint
            if (!fp.isNullOrEmpty()) {
                SettingsRow(
                    title = "Copy full key",
                    subtitle = fp.take(16) + "…",
                    onClick = { clipboard.setText(androidx.compose.ui.text.AnnotatedString(fp)) },
                ) { Text("Copy", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = p.accent) }
                GroupDivider()
            }
            SettingsRow(
                title = "Forget this computer…",
                subtitle = "Removes this device's pairing key for ${c.name}",
                onClick = { forgetting = true },
            ) {
                Text("Forget", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = p.red)
            }
        }
    }
    if (forgetting) ForgetDialog(model, c, onDone = { forgetting = false }, after = { model.pop() })
}
