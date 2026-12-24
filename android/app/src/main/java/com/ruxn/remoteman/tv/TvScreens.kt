package com.ruxn.remoteman.tv

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Settings
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.tv.material3.Border
import androidx.tv.material3.Button
import androidx.tv.material3.Card
import androidx.tv.material3.CardDefaults
import androidx.tv.material3.Icon
import androidx.tv.material3.ListItem
import androidx.tv.material3.ListItemDefaults
import androidx.tv.material3.MaterialTheme
import androidx.tv.material3.OutlinedButton
import androidx.tv.material3.RadioButton
import androidx.tv.material3.Switch
import androidx.tv.material3.Text
import com.ruxn.remoteman.AccentChoice
import com.ruxn.remoteman.AppModel
import com.ruxn.remoteman.CodecChoice
import com.ruxn.remoteman.Computer
import com.ruxn.remoteman.Decoders
import com.ruxn.remoteman.Found
import com.ruxn.remoteman.LocalRmPalette
import com.ruxn.remoteman.OsChip
import com.ruxn.remoteman.Placement
import com.ruxn.remoteman.RemotemanMark
import com.ruxn.remoteman.Resolution
import com.ruxn.remoteman.Screen
import com.ruxn.remoteman.StatusPill
import com.ruxn.remoteman.appVersion
import com.ruxn.remoteman.osPreviewBrush
import com.ruxn.remoteman.phone.defaultAddress
import com.ruxn.remoteman.refreshChoices
import com.ruxn.remoteman.refreshTitle

@Composable
private fun Title(text: String, sub: String? = null) {
    val p = LocalRmPalette.current
    Column(Modifier.padding(bottom = 18.dp)) {
        Text(text, fontSize = 28.sp, fontWeight = FontWeight.SemiBold, color = p.text)
        sub?.let { Text(it, fontSize = 14.sp, color = p.muted, modifier = Modifier.padding(top = 4.dp)) }
    }
}

/** The computers, as cinema 16:9 cards: OK connects, holding OK opens the computer's settings. */
@Composable
fun TvComputers(model: AppModel) {
    val p = LocalRmPalette.current
    val computers = model.store.computers.sortedByDescending { it.lastUsed ?: it.added }
    val first = rememberInitialFocus()
    DisposableEffect(Unit) {
        model.lookNearby(true)
        onDispose { model.lookNearby(false) }
    }
    val nearby = model.nearbyNew

    Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(18.dp)) {
        // Brand header matching PC apps
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(14.dp)) {
                RemotemanMark(size = 38.dp)
                Column {
                    Text("remoteman", fontSize = 26.sp, fontWeight = FontWeight.SemiBold, color = p.text)
                    Text(
                        if (computers.isEmpty()) "Start remoteman on your computer with pairing on, then add it here."
                        else "Choose a computer · Hold OK for its settings",
                        fontSize = 13.sp,
                        color = p.muted,
                    )
                }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
                OutlinedButton(onClick = { model.push(Screen.Add) }) {
                    Icon(Icons.Default.Add, contentDescription = null, modifier = Modifier.size(18.dp))
                    Spacer(Modifier.width(8.dp))
                    Text("Add computer")
                }
                OutlinedButton(onClick = { model.push(Screen.Settings) }) {
                    Icon(Icons.Default.Settings, contentDescription = null, modifier = Modifier.size(18.dp))
                    Spacer(Modifier.width(8.dp))
                    Text("Settings")
                }
            }
        }

        model.note?.let {
            Box(
                Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(14.dp))
                    .background(p.redBg)
                    .border(1.dp, p.red.copy(alpha = 0.35f), RoundedCornerShape(14.dp))
                    .padding(14.dp),
            ) { Text(it, color = p.red, fontSize = 14.sp) }
        }
        model.info?.let { info ->
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(16.dp),
                modifier = Modifier
                    .clip(RoundedCornerShape(14.dp))
                    .background(p.accentBg)
                    .border(1.dp, p.accent.copy(alpha = 0.35f), RoundedCornerShape(14.dp))
                    .padding(horizontal = 16.dp, vertical = 10.dp),
            ) {
                Text(info, fontSize = 14.sp, color = p.text)
                OutlinedButton(onClick = { model.cancelWake() }) { Text("Cancel") }
            }
        }

        // Paired computers row
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("YOUR COMPUTERS", fontSize = 11.sp, fontWeight = FontWeight.SemiBold, letterSpacing = 1.sp, color = p.muted)
            LazyRow(horizontalArrangement = Arrangement.spacedBy(18.dp), contentPadding = PaddingValues(horizontal = 8.dp, vertical = 12.dp)) {
                items(computers, key = { it.id }) { c ->
                    ComputerCard(
                        c = c,
                        online = model.seen(c) != null,
                        canWake = model.canWake(c),
                        modifier = Modifier.then(if (c == computers.first()) Modifier.focusRequester(first) else Modifier),
                        onClick = { model.connect(c) },
                        onLongClick = { model.push(Screen.Computer(c.id)) },
                    )
                }
                item {
                    val shape = RoundedCornerShape(18.dp)
                    Card(
                        onClick = { model.push(Screen.Add) },
                        shape = CardDefaults.shape(shape),
                        colors = CardDefaults.colors(containerColor = p.card, focusedContainerColor = p.surface0),
                        border = CardDefaults.border(
                            border = Border(BorderStroke(1.dp, p.border), shape = shape),
                            focusedBorder = Border(BorderStroke(2.dp, p.accent), shape = shape),
                        ),
                        scale = CardDefaults.scale(focusedScale = 1.03f),
                        modifier = Modifier.size(266.dp, 176.dp).then(if (computers.isEmpty()) Modifier.focusRequester(first) else Modifier),
                    ) {
                        Column(Modifier.fillMaxSize(), verticalArrangement = Arrangement.Center, horizontalAlignment = Alignment.CenterHorizontally) {
                            Box(Modifier.size(48.dp).clip(CircleShape).background(p.surface0), contentAlignment = Alignment.Center) {
                                Icon(Icons.Default.Add, contentDescription = null, tint = p.accent, modifier = Modifier.size(26.dp))
                            }
                            Spacer(Modifier.height(10.dp))
                            Text("Add a computer", fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = p.text)
                            Text("Pair by address", fontSize = 12.sp, color = p.muted)
                        }
                    }
                }
            }
        }

        // Nearby row + controller readiness hint
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.Bottom, horizontalArrangement = Arrangement.SpaceBetween) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text("NEARBY", fontSize = 11.sp, fontWeight = FontWeight.SemiBold, letterSpacing = 1.sp, color = p.muted)
                    if (model.nearby.looking && !model.nearbyNeedsPermission) {
                        Box(Modifier.size(6.dp).clip(CircleShape).background(p.green))
                    }
                }
                Text(
                    when {
                        model.nearbyNeedsPermission -> "remoteman can find computers on this network once it may reach them."
                        nearby.isNotEmpty() -> "Running remoteman on this network, not paired with this TV. Press OK to pair."
                        model.nearby.looking -> "Looking for computers running remoteman on this network…"
                        else -> "Not looking: this TV may not be on a network."
                    },
                    fontSize = 13.sp,
                    color = p.muted,
                )
                if (model.nearbyNeedsPermission) {
                    OutlinedButton(onClick = { model.allowNearby() }, modifier = Modifier.padding(top = 6.dp)) { Text("Find computers nearby") }
                }
            }
            Box(
                Modifier
                    .clip(CircleShape)
                    .background(p.card)
                    .border(1.dp, p.border, CircleShape)
                    .padding(horizontal = 14.dp, vertical = 7.dp),
            ) {
                Text(
                    "Gamepads ready · Rumble ${if (model.prefs.rumble) "on" else "off"}",
                    fontSize = 12.sp,
                    color = p.subtext,
                )
            }
        }

        if (nearby.isNotEmpty()) {
            LazyRow(horizontalArrangement = Arrangement.spacedBy(18.dp), contentPadding = PaddingValues(horizontal = 6.dp, vertical = 8.dp)) {
                items(nearby, key = { it.name }) { f -> NearbyCard(f, onClick = { model.pairNearby(f) }) }
            }
        }
    }
}

@Composable
private fun NearbyCard(f: Found, onClick: () -> Unit) {
    val p = LocalRmPalette.current
    val shape = RoundedCornerShape(16.dp)
    Card(
        onClick = { if (f.address != null) onClick() },
        shape = CardDefaults.shape(shape),
        colors = CardDefaults.colors(containerColor = p.card, focusedContainerColor = p.surface0),
        border = CardDefaults.border(
            border = Border(BorderStroke(1.dp, p.border), shape = shape),
            focusedBorder = Border(BorderStroke(2.dp, p.accent), shape = shape),
        ),
        scale = CardDefaults.scale(focusedScale = 1.04f),
        modifier = Modifier.size(260.dp, 88.dp),
    ) {
        Row(
            Modifier.fillMaxSize().padding(horizontal = 16.dp, vertical = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Box(Modifier.size(40.dp).clip(RoundedCornerShape(10.dp)).background(p.surface0), contentAlignment = Alignment.Center) {
                Text(f.name.trim().take(1).uppercase(), fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = p.accent)
            }
            Column(Modifier.weight(1f)) {
                Text(f.name, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = p.text, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(
                    listOfNotNull(f.osLine.ifEmpty { null }, if (f.address != null) "OK to pair" else "Finding address…").joinToString(" · "),
                    fontSize = 12.sp,
                    color = p.muted,
                    maxLines = 1,
                )
            }
        }
    }
}

@Composable
private fun ComputerCard(
    c: Computer,
    online: Boolean,
    canWake: Boolean,
    modifier: Modifier,
    onClick: () -> Unit,
    onLongClick: () -> Unit,
) {
    val p = LocalRmPalette.current
    val shape = RoundedCornerShape(18.dp)
    Card(
        onClick = onClick,
        onLongClick = onLongClick,
        shape = CardDefaults.shape(shape),
        colors = CardDefaults.colors(containerColor = p.card, focusedContainerColor = p.card),
        border = CardDefaults.border(
            border = Border(BorderStroke(1.dp, p.border), shape = shape),
            focusedBorder = Border(BorderStroke(2.dp, p.accent), shape = shape),
        ),
        scale = CardDefaults.scale(focusedScale = 1.03f),
        modifier = modifier.size(266.dp, 176.dp),
    ) {
        Column(Modifier.fillMaxSize()) {
            // OS-tinted display preview header matching desktop cards
            Row(
                Modifier
                    .fillMaxWidth()
                    .height(86.dp)
                    .background(osPreviewBrush(c.os))
                    .padding(horizontal = 14.dp, vertical = 12.dp),
                verticalAlignment = Alignment.Bottom,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                OsChip(c.osLine.takeIf { it != c.address } ?: "Computer")
                StatusPill(online = online, canWake = canWake)
            }
            Column(
                Modifier.fillMaxSize().padding(horizontal = 16.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(c.name, fontSize = 17.sp, fontWeight = FontWeight.SemiBold, color = p.text, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(c.address, fontSize = 12.sp, fontFamily = FontFamily.Monospace, color = p.muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    Text(c.usedLine() ?: if (c.paired) "Paired" else "Not paired yet", fontSize = 12.sp, color = p.subtext, maxLines = 1)
                }
            }
        }
    }
}

/**
 * Adding a computer by its address (a TV has no camera for the code). With an address there
 * already, focus starts on the button, so OK connects instead of opening the keyboard.
 */
@Composable
fun TvAdd(model: AppModel) {
    val p = LocalRmPalette.current
    var address by rememberSaveable { mutableStateOf(defaultAddress()) }
    var name by rememberSaveable { mutableStateOf("") }
    var hostKey by rememberSaveable { mutableStateOf("") }
    val add = { if (address.isNotBlank()) model.add(name, address, hostKey.ifBlank { null }) }
    val focus = rememberInitialFocus()
    Row(Modifier.fillMaxSize(), horizontalArrangement = Arrangement.spacedBy(48.dp)) {
        Column(Modifier.weight(1f)) {
            Title("Add a computer", "Pair this TV with a computer on your network")
            Text(
                "Start remoteman on the computer with pairing on. The first connection shows a six-digit code on both screens for confirmation.\n\n" +
                    "Use the computer's name or IP address, for example my-pc or 192.168.1.20. Add :port if it isn't 7791.",
                fontSize = 14.sp,
                color = p.subtext,
            )
        }
        Column(
            Modifier
                .weight(1f)
                .clip(RoundedCornerShape(22.dp))
                .background(p.card)
                .border(1.dp, p.border, RoundedCornerShape(22.dp))
                .padding(24.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            TvTextField(
                value = address, onValueChange = { address = it }, label = "Address",
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, autoCorrectEnabled = false, imeAction = ImeAction.Go),
                onDone = { add() },
                modifier = Modifier.fillMaxWidth().then(if (address.isBlank()) Modifier.focusRequester(focus) else Modifier),
            )
            TvTextField(
                value = name, onValueChange = { name = it }, label = "Name (optional)",
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Next), onDone = {},
                modifier = Modifier.fillMaxWidth(),
            )
            TvTextField(
                value = hostKey, onValueChange = { hostKey = it }, label = "Host key (optional, for WAN)",
                keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, imeAction = ImeAction.Done), onDone = { add() },
                modifier = Modifier.fillMaxWidth(),
            )
            Button(onClick = add, enabled = address.isNotBlank(), modifier = if (address.isNotBlank()) Modifier.focusRequester(focus) else Modifier) {
                Text("Pair and connect")
            }
        }
    }
}

@Composable
private fun tvListItemColors() = LocalRmPalette.current.let { p ->
    ListItemDefaults.colors(
        containerColor = p.card,
        contentColor = p.text,
        focusedContainerColor = p.surface0,
        focusedContentColor = p.text,
        pressedContainerColor = p.surface1,
        pressedContentColor = p.text,
        selectedContainerColor = p.accentBg,
        selectedContentColor = p.text,
        focusedSelectedContainerColor = p.accentBg,
        focusedSelectedContentColor = p.text,
    )
}

@Composable
private fun tvListItemBorder() = LocalRmPalette.current.let { p ->
    val shape = RoundedCornerShape(14.dp)
    ListItemDefaults.border(
        border = Border(BorderStroke(1.dp, p.border), shape = shape),
        focusedBorder = Border(BorderStroke(2.dp, p.accent), shape = shape),
        selectedBorder = Border(BorderStroke(1.dp, p.accent.copy(alpha = 0.5f)), shape = shape),
        focusedSelectedBorder = Border(BorderStroke(2.dp, p.accent), shape = shape),
    )
}

@Composable
private fun tvListItemShape() = ListItemDefaults.shape(shape = RoundedCornerShape(14.dp))

@Composable
private fun tvListItemScale() = ListItemDefaults.scale(focusedScale = 1.015f)

/** A list of choices (one setting's), replacing the settings list until one is picked or Back. */
@Composable
private fun <T> ChoiceList(
    title: String,
    value: T,
    choices: List<T>,
    label: (T) -> String,
    detail: (T) -> String? = { null },
    onChoose: (T) -> Unit,
    onClose: () -> Unit,
) {
    BackHandler(onBack = onClose)
    val focus = rememberInitialFocus(title)
    val colors = tvListItemColors()
    val border = tvListItemBorder()
    val shape = tvListItemShape()
    val scale = tvListItemScale()
    Column(Modifier.fillMaxSize()) {
        Title(title)
        LazyColumn(
            Modifier.width(640.dp),
            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            items(choices) { c ->
                ListItem(
                    selected = c == value,
                    onClick = { onChoose(c); onClose() },
                    colors = colors,
                    border = border,
                    shape = shape,
                    scale = scale,
                    leadingContent = { RadioButton(selected = c == value, onClick = null) },
                    headlineContent = { Text(label(c)) },
                    supportingContent = detail(c)?.let { d -> { Text(d) } },
                    modifier = if (c == value) Modifier.focusRequester(focus) else Modifier,
                )
            }
        }
    }
}

@Composable
fun TvSettings(model: AppModel) {
    val prefs = model.prefs
    val p = LocalRmPalette.current
    var choosing by remember { mutableStateOf<String?>(null) }
    when (choosing) {
        "placement" -> return ChoiceList("On the computer, this TV is", prefs.placement, Placement.entries, { it.title }, { it.detail }, { prefs.placement(it) }) { choosing = null }
        "resolution" -> return ChoiceList("Resolution", prefs.resolution, Resolution.entries, { it.title }, onChoose = { prefs.resolution(it) }) { choosing = null }
        "refresh" -> return ChoiceList("Refresh rate", prefs.refresh, refreshChoices, ::refreshTitle, onChoose = { prefs.refresh(it) }) { choosing = null }
        "codec" -> return ChoiceList("Video codec", prefs.codec, CodecChoice.entries, { it.title }, { it.detail }, { model.codec(it) }) { choosing = null }
        "accent" -> return ChoiceList("Accent color", prefs.accent, AccentChoice.entries, { it.title }, onChoose = { prefs.accent(it) }) { choosing = null }
        "wan-relay" -> {
            BackHandler { choosing = null }
            var rAddr by remember { mutableStateOf(prefs.relayAddr) }
            var rTls by remember { mutableStateOf(prefs.relayTls) }
            var rFp by remember { mutableStateOf(prefs.relayTlsFp) }
            var rTok by remember { mutableStateOf(prefs.relayToken) }
            val rf = rememberInitialFocus("wan-relay")
            Column(Modifier.fillMaxSize()) {
                Title("WAN Relay", "Direct LAN is always tried first; relay is used when unreachable")
                Column(
                    Modifier.width(560.dp).clip(RoundedCornerShape(22.dp)).background(p.card).border(1.dp, p.border, RoundedCornerShape(22.dp)).padding(24.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    TvTextField(value = rAddr, onValueChange = { rAddr = it }, label = "Relay address (host:3478 or tls://host:443)", keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, autoCorrectEnabled = false, imeAction = ImeAction.Next), onDone = {}, modifier = Modifier.fillMaxWidth().focusRequester(rf))
                    TvTextField(value = rTls, onValueChange = { rTls = it }, label = "TLS/TCP 443 fallback (optional)", keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, autoCorrectEnabled = false, imeAction = ImeAction.Next), onDone = {}, modifier = Modifier.fillMaxWidth())
                    TvTextField(value = rFp, onValueChange = { rFp = it }, label = "TLS cert SHA-256 pin (optional)", keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, imeAction = ImeAction.Next), onDone = {}, modifier = Modifier.fillMaxWidth())
                    TvTextField(value = rTok, onValueChange = { rTok = it }, label = "Relay token (optional)", keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, imeAction = ImeAction.Done), onDone = {}, modifier = Modifier.fillMaxWidth())
                    Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        Button(onClick = { model.relay(com.ruxn.remoteman.RelayConfig(rAddr, rTls, rFp, rTok)); choosing = null }) { Text("Save") }
                        Button(onClick = { model.relay(com.ruxn.remoteman.RelayConfig()); choosing = null }) { Text("Clear") }
                    }
                }
            }
            return
        }
    }
    val focus = rememberInitialFocus()
    val caps = remember { Decoders.capabilities() }
    val itemColors = tvListItemColors()
    val itemBorder = tvListItemBorder()
    val itemShape = tvListItemShape()
    val itemScale = tvListItemScale()

    Column(Modifier.fillMaxSize()) {
        Title("Settings", "Android TV · D-pad & gamepad navigation")
        Row(Modifier.fillMaxSize(), horizontalArrangement = Arrangement.spacedBy(28.dp)) {
            LazyColumn(
                Modifier.weight(3f),
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                item {
                    ListItem(
                        selected = false, onClick = { choosing = "codec" }, colors = itemColors, border = itemBorder, shape = itemShape, scale = itemScale,
                        headlineContent = { Text("Video codec") },
                        supportingContent = { Text("${prefs.codec.title} · 10-bit preferred with 8-bit fallback") },
                        modifier = Modifier.focusRequester(focus),
                    )
                }
                item {
                    ListItem(
                        selected = false, onClick = { model.gamingMode(!prefs.gamingMode) }, colors = itemColors, border = itemBorder, shape = itemShape, scale = itemScale,
                        headlineContent = { Text("Gaming Mode") },
                        supportingContent = { Text("Low-latency WAN profile: AV1 / 8-bit SDR and adaptive bitrate cap") },
                        trailingContent = { Switch(checked = prefs.gamingMode, onCheckedChange = null) },
                    )
                }
                item {
                    ListItem(
                        selected = false, onClick = { choosing = "placement" }, colors = itemColors, border = itemBorder, shape = itemShape, scale = itemScale,
                        headlineContent = { Text("On the computer, this TV is") },
                        supportingContent = { Text(prefs.placement.title) },
                    )
                }
                item {
                    ListItem(
                        selected = false, onClick = { choosing = "resolution" }, colors = itemColors, border = itemBorder, shape = itemShape, scale = itemScale,
                        headlineContent = { Text("Resolution") },
                        supportingContent = { Text(prefs.resolution.title) },
                    )
                }
                item {
                    ListItem(
                        selected = false, onClick = { choosing = "refresh" }, colors = itemColors, border = itemBorder, shape = itemShape, scale = itemScale,
                        headlineContent = { Text("Refresh rate") },
                        supportingContent = { Text(refreshTitle(prefs.refresh)) },
                    )
                }
                item {
                    ListItem(
                        selected = false, onClick = { model.pointerCapture(!prefs.pointerCapture) }, colors = itemColors, border = itemBorder, shape = itemShape, scale = itemScale,
                        headlineContent = { Text("Mouse pointer capture") },
                        supportingContent = { Text("Relative mouse over QUIC datagrams for external mice") },
                        trailingContent = { Switch(checked = prefs.pointerCapture, onCheckedChange = null) },
                    )
                }
                item {
                    ListItem(
                        selected = false, onClick = { model.rumble(!prefs.rumble) }, colors = itemColors, border = itemBorder, shape = itemShape, scale = itemScale,
                        headlineContent = { Text("Controller rumble") },
                        supportingContent = { Text("Vibration feedback on supported controllers") },
                        trailingContent = { Switch(checked = prefs.rumble, onCheckedChange = null) },
                    )
                }
                item {
                    ListItem(
                        selected = false, onClick = { model.sound(!prefs.sound) }, colors = itemColors, border = itemBorder, shape = itemShape, scale = itemScale,
                        headlineContent = { Text("Play the computer's sound") },
                        supportingContent = { Text("AAudio low-latency on this TV when a session starts") },
                        trailingContent = { Switch(checked = prefs.sound, onCheckedChange = null) },
                    )
                }
                item {
                    ListItem(
                        selected = false, onClick = { prefs.showStats(!prefs.showStats) }, colors = itemColors, border = itemBorder, shape = itemShape, scale = itemScale,
                        headlineContent = { Text("Show statistics HUD") },
                        supportingContent = { Text("FPS, latency, bitrate, and sound buffer over the picture") },
                        trailingContent = { Switch(checked = prefs.showStats, onCheckedChange = null) },
                    )
                }
                item {
                    ListItem(
                        selected = false, onClick = { choosing = "wan-relay" }, colors = itemColors, border = itemBorder, shape = itemShape, scale = itemScale,
                        headlineContent = { Text("WAN Relay") },
                        supportingContent = { Text(prefs.relayAddr.ifBlank { "Off (direct LAN only)" }) },
                    )
                }
                item {
                    ListItem(
                        selected = false, onClick = { choosing = "accent" }, colors = itemColors, border = itemBorder, shape = itemShape, scale = itemScale,
                        headlineContent = { Text("Accent color") },
                        supportingContent = { Text(prefs.accent.title) },
                    )
                }
                item {
                    val uri = androidx.compose.ui.platform.LocalUriHandler.current
                    ListItem(
                        selected = false, onClick = { com.ruxn.remoteman.phone.openPolicy(uri) }, colors = itemColors, border = itemBorder, shape = itemShape, scale = itemScale,
                        headlineContent = { Text("Privacy policy") },
                        supportingContent = { Text(com.ruxn.remoteman.phone.PRIVACY_URL.removePrefix("https://")) },
                    )
                }
            }

            // Right hardware & version summary card
            Column(
                Modifier
                    .weight(2f)
                    .clip(RoundedCornerShape(20.dp))
                    .background(p.card)
                    .border(1.dp, p.border, RoundedCornerShape(20.dp))
                    .padding(20.dp),
                verticalArrangement = Arrangement.SpaceBetween,
            ) {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text("HARDWARE DECODERS", fontSize = 11.sp, fontWeight = FontWeight.SemiBold, letterSpacing = 1.sp, color = p.muted)
                    for (c in caps) {
                        Column(
                            Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(12.dp))
                                .background(p.surface0)
                                .padding(horizontal = 12.dp, vertical = 10.dp),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                                Text(c.label, fontSize = 13.sp, fontWeight = FontWeight.Medium, color = p.text)
                                Text(
                                    if (c.decoder == null) "Unavailable" else if (c.lowLatency) "HW Low-Latency" else "Ready",
                                    fontSize = 11.sp,
                                    fontFamily = FontFamily.Monospace,
                                    color = if (c.decoder != null) p.green else p.muted,
                                )
                            }
                            c.decoder?.let {
                                Text(it, fontSize = 11.sp, fontFamily = FontFamily.Monospace, color = p.muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
                            }
                        }
                    }
                }
                Row(
                    Modifier.fillMaxWidth().padding(top = 12.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text("remoteman ${appVersion()}", fontSize = 12.sp, fontFamily = FontFamily.Monospace, color = p.muted)
                    Text("Accent: ${prefs.accent.title}", fontSize = 12.sp, color = p.accent)
                }
            }
        }
    }
}

/** One computer: connect, where this TV's display goes on it, forget it. */
@Composable
fun TvComputer(model: AppModel, id: String) {
    val p = LocalRmPalette.current
    val c = model.store.get(id) ?: run { model.pop(); return }
    var confirm by remember { mutableStateOf(false) }
    var editingAddress by remember { mutableStateOf(false) }
    var addressDraft by remember(id, c.address) { mutableStateOf(c.address) }
    var addressError by remember { mutableStateOf<String?>(null) }
    DisposableEffect(Unit) {
        model.lookNearby(true)
        onDispose { model.lookNearby(false) }
    }
    val focus = rememberInitialFocus()
    val itemColors = tvListItemColors()
    val itemBorder = tvListItemBorder()
    val itemShape = tvListItemShape()
    val itemScale = tvListItemScale()

    Row(Modifier.fillMaxSize(), horizontalArrangement = Arrangement.spacedBy(48.dp)) {
        Column(Modifier.weight(1f).fillMaxHeight(), verticalArrangement = Arrangement.spacedBy(16.dp)) {
            Title(c.name, listOfNotNull(c.address, c.os?.let { c.osLine }, c.usedLine() ?: if (!c.paired) "Not paired yet" else null).joinToString(" · "))
            Button(onClick = { model.connect(c) }, modifier = Modifier.focusRequester(focus)) { Text("Connect") }
            if (model.canWake(c)) OutlinedButton(onClick = { model.pop(); model.wake(c) }) { Text("Wake and connect") }
            if (!editingAddress) {
                OutlinedButton(onClick = { addressDraft = c.address; addressError = null; editingAddress = true }) { Text("Edit address") }
            } else {
                val saveAddress = {
                    val err = model.store.readdress(c.id, addressDraft)
                    addressError = err
                    if (err == null) editingAddress = false
                }
                TvTextField(
                    value = addressDraft,
                    onValueChange = { addressDraft = it; addressError = null },
                    label = "Address",
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, autoCorrectEnabled = false, imeAction = ImeAction.Done),
                    onDone = saveAddress,
                    modifier = Modifier.fillMaxWidth(),
                )
                addressError?.let { Text(it, color = p.red, fontSize = 13.sp) }
                Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                    Button(onClick = saveAddress) { Text("Save") }
                    OutlinedButton(onClick = { editingAddress = false; addressError = null }) { Text("Cancel") }
                }
            }
            if (!confirm) {
                OutlinedButton(onClick = { confirm = true }) { Text("Forget this computer") }
            } else {
                Text("Its key is removed from this TV, so connecting again needs pairing again. Revoke this TV on the computer too.", color = p.subtext, fontSize = 13.sp)
                Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                    val f = rememberInitialFocus("confirm")
                    OutlinedButton(onClick = { confirm = false }, modifier = Modifier.focusRequester(f)) { Text("Keep it") }
                    Button(onClick = { model.store.forget(c); model.pop() }) { Text("Forget") }
                }
            }
        }
        Column(Modifier.weight(1f)) {
            Text("ON ${c.name.uppercase()}, THIS TV IS", fontSize = 11.sp, fontWeight = FontWeight.SemiBold, letterSpacing = 1.sp, color = p.muted, modifier = Modifier.padding(bottom = 12.dp))
            val choices: List<Placement?> = listOf(null) + Placement.entries
            LazyColumn(
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                items(choices) { pl ->
                    ListItem(
                        selected = c.placement == pl,
                        onClick = { model.store.update(c.copy(placement = pl)) },
                        colors = itemColors,
                        border = itemBorder,
                        shape = itemShape,
                        scale = itemScale,
                        leadingContent = { RadioButton(selected = c.placement == pl, onClick = null) },
                        headlineContent = { Text(pl?.title ?: "As in Settings") },
                        supportingContent = { Text(pl?.detail ?: model.prefs.placement.title) },
                    )
                }
            }
        }
    }
}
