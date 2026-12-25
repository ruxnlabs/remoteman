package com.ruxn.remoteman.phone

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.ruxn.remoteman.AppModel
import com.ruxn.remoteman.Computer
import com.ruxn.remoteman.Found
import com.ruxn.remoteman.LocalRmPalette
import com.ruxn.remoteman.OsChip
import com.ruxn.remoteman.RemotemanMark
import com.ruxn.remoteman.Screen
import com.ruxn.remoteman.StatusPill
import com.ruxn.remoteman.osPreviewBrush

/** The computers this device knows: tap one to connect; add or pair another. */
@Composable
fun ComputersScreen(model: AppModel) {
    val p = LocalRmPalette.current
    var forgetting by remember { mutableStateOf<Computer?>(null) }
    DisposableEffect(Unit) {
        model.lookNearby(true)
        onDispose { model.lookNearby(false) }
    }
    val computers = model.store.computers.sortedByDescending { it.lastUsed ?: it.added }
    val nearby = model.nearbyNew
    val onlineCount = computers.count { model.seen(it) != null }
    val asleepCount = computers.count { model.seen(it) == null && model.canWake(it) }
    val summaryLine = when {
        computers.isEmpty() -> "No computers paired"
        else -> {
            val parts = buildList {
                if (onlineCount > 0) add("$onlineCount online")
                if (asleepCount > 0) add("$asleepCount asleep")
            }
            if (parts.isEmpty()) "${computers.size} paired" else parts.joinToString(" · ")
        }
    }

    Column(
        Modifier
            .fillMaxSize()
            .background(p.base)
            .statusBarsPadding()
            .navigationBarsPadding(),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        // Brand top bar matching desktop remoteman
        Row(
            Modifier
                .widthIn(max = 720.dp)
                .fillMaxWidth()
                .padding(horizontal = 20.dp, vertical = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                RemotemanMark(size = 30.dp)
                Column {
                    Text("Computers", fontSize = 22.sp, fontWeight = FontWeight.SemiBold, color = p.text)
                    Text(summaryLine, fontSize = 12.sp, color = p.muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Box(
                    Modifier
                        .heightIn(min = 48.dp)
                        .clip(CircleShape)
                        .clickable { model.push(Screen.Add) },
                    contentAlignment = Alignment.Center,
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                        modifier = Modifier
                            .clip(CircleShape)
                            .background(p.accent)
                            .padding(horizontal = 14.dp, vertical = 8.dp),
                    ) {
                        Icon(Icons.Default.Add, contentDescription = null, tint = p.onAccent, modifier = Modifier.size(16.dp))
                        Text("Pair", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = p.onAccent)
                    }
                }
                Box(
                    Modifier
                        .size(48.dp)
                        .clip(CircleShape)
                        .clickable { model.push(Screen.Settings) },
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
                        Icon(Icons.Default.Settings, contentDescription = "Settings", tint = p.text, modifier = Modifier.size(18.dp))
                    }
                }
            }
        }

        LazyColumn(
            modifier = Modifier.widthIn(max = 720.dp).fillMaxSize(),
            contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 32.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            model.note?.let { note ->
                item {
                    Box(
                        Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(18.dp))
                            .background(p.redBg)
                            .border(1.dp, p.red.copy(alpha = 0.35f), RoundedCornerShape(18.dp))
                            .padding(14.dp),
                    ) {
                        Text(note, fontSize = 13.sp, color = p.red)
                    }
                }
            }
            model.info?.let { info ->
                item {
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(18.dp))
                            .background(p.accentBg)
                            .border(1.dp, p.accent.copy(alpha = 0.35f), RoundedCornerShape(18.dp))
                            .padding(horizontal = 14.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(info, fontSize = 13.sp, color = p.text, modifier = Modifier.weight(1f))
                        TextButton(onClick = { model.cancelWake() }) { Text("Cancel", color = p.accent) }
                    }
                }
            }

            if (computers.isEmpty()) {
                item { Empty(model) }
            }

            items(computers, key = { it.id }) { c ->
                ComputerCard(
                    c = c,
                    online = model.seen(c) != null,
                    canWake = model.canWake(c),
                    onConnect = { model.connect(c) },
                    onSettings = { model.push(Screen.Computer(c.id)) },
                    onWake = { model.wake(c) },
                    onForget = { forgetting = c },
                )
            }

            // Nearby grouped inset section
            item(key = "nearby-section") {
                Column(Modifier.padding(top = 8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Row(
                        Modifier.fillMaxWidth().padding(horizontal = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            "Nearby on this network",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = p.muted,
                        )
                        if (model.nearby.looking && !model.nearbyNeedsPermission) {
                            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                                Box(Modifier.size(6.dp).clip(CircleShape).background(p.live))
                                Text("Scanning", fontSize = 11.sp, color = p.live)
                            }
                        }
                    }

                    if (model.nearbyNeedsPermission) {
                        Column(
                            Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(18.dp))
                                .background(p.card)
                                .border(1.dp, p.border, RoundedCornerShape(18.dp))
                                .padding(16.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            Text("remoteman can find computers on this network once it may reach them.", fontSize = 13.sp, color = p.subtext)
                            OutlinedButton(onClick = { model.allowNearby() }) { Text("Find computers nearby") }
                        }
                    } else if (nearby.isNotEmpty()) {
                        Column(
                            Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(18.dp))
                                .background(p.card)
                                .border(1.dp, p.border, RoundedCornerShape(18.dp)),
                        ) {
                            nearby.forEachIndexed { idx, f ->
                                if (idx > 0) Box(Modifier.fillMaxWidth().height(1.dp).background(p.border))
                                NearbyRow(f, onPair = { model.pairNearby(f) })
                            }
                        }
                    } else {
                        Box(
                            Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(18.dp))
                                .background(p.card)
                                .border(1.dp, p.border, RoundedCornerShape(18.dp))
                                .padding(16.dp),
                        ) {
                            Text(
                                if (model.nearby.looking) "Looking for computers running remoteman on this network…"
                                else "Not looking: this ${model.session.deviceKind} may not be on a network.",
                                fontSize = 13.sp,
                                color = p.muted,
                            )
                        }
                    }

                    Row(
                        Modifier.fillMaxWidth().padding(horizontal = 4.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("Or pair by QR code or address", fontSize = 12.sp, color = p.muted)
                        Box(
                            Modifier
                                .heightIn(min = 48.dp)
                                .clip(CircleShape)
                                .clickable { model.push(Screen.Scan) }
                                .padding(horizontal = 8.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                "Scan QR",
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                                color = p.accent,
                            )
                        }
                    }
                }
            }
        }
    }
    forgetting?.let { c -> ForgetDialog(model, c, onDone = { forgetting = null }) }
}

@Composable
private fun Empty(model: AppModel) {
    val p = LocalRmPalette.current
    Column(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(18.dp))
            .background(p.card)
            .border(1.dp, p.border, RoundedCornerShape(18.dp))
            .padding(28.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        RemotemanMark(size = 44.dp)
        Text("No computers yet", fontSize = 19.sp, fontWeight = FontWeight.SemiBold, color = p.text)
        Text(
            "Start remoteman on your computer with pairing on, then add it here by its code or address.",
            fontSize = 13.sp,
            textAlign = TextAlign.Center,
            color = p.muted,
        )
        Spacer(Modifier.height(4.dp))
        Button(
            onClick = { model.push(Screen.Add) },
            modifier = Modifier.heightIn(min = 48.dp),
            colors = ButtonDefaults.buttonColors(containerColor = p.accent, contentColor = p.onAccent),
            shape = CircleShape,
        ) {
            Text("Add a computer", fontWeight = FontWeight.SemiBold)
        }
    }
}

@Composable
private fun ComputerCard(
    c: Computer,
    online: Boolean,
    canWake: Boolean,
    onConnect: () -> Unit,
    onSettings: () -> Unit,
    onWake: () -> Unit,
    onForget: () -> Unit,
) {
    val p = LocalRmPalette.current
    var menu by remember { mutableStateOf(false) }
    val shape = RoundedCornerShape(18.dp)
    Column(
        Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(p.card)
            .border(1.dp, p.border, shape)
            .clickable(onClick = onConnect),
    ) {
        // OS-tinted preview header matching desktop cards
        Row(
            Modifier
                .fillMaxWidth()
                .height(74.dp)
                .background(osPreviewBrush(c.os))
                .padding(horizontal = 14.dp, vertical = 12.dp),
            verticalAlignment = Alignment.Bottom,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            OsChip(c.osLine.takeIf { it != c.address } ?: "Computer")
            StatusPill(online = online, canWake = canWake)
        }

        // Card footer with host details + primary action + overflow
        Row(
            Modifier.fillMaxWidth().padding(start = 14.dp, end = 6.dp, top = 8.dp, bottom = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Column(Modifier.weight(1f).padding(end = 4.dp)) {
                Text(c.name, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = p.text, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Spacer(Modifier.height(2.dp))
                val meta = listOfNotNull(c.address, c.usedLine() ?: if (!c.paired) "Not paired yet" else null).joinToString(" · ")
                Text(meta, fontSize = 12.sp, color = p.muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }

            if (!online && canWake) {
                Box(
                    Modifier
                        .heightIn(min = 48.dp)
                        .clip(CircleShape)
                        .clickable(onClick = onWake),
                    contentAlignment = Alignment.Center,
                ) {
                    Box(
                        Modifier
                            .clip(CircleShape)
                            .background(p.surface0)
                            .border(1.dp, p.borderStrong, CircleShape)
                            .padding(horizontal = 14.dp, vertical = 8.dp),
                    ) {
                        Text("Wake", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = p.text)
                    }
                }
            } else {
                Box(
                    Modifier
                        .heightIn(min = 48.dp)
                        .clip(CircleShape)
                        .clickable(onClick = onConnect),
                    contentAlignment = Alignment.Center,
                ) {
                    Box(
                        Modifier
                            .clip(CircleShape)
                            .background(p.surface0)
                            .border(1.dp, p.borderStrong, CircleShape)
                            .padding(horizontal = 14.dp, vertical = 8.dp),
                    ) {
                        Text("Connect", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = p.text)
                    }
                }
            }

            Box {
                Box(
                    Modifier
                        .size(48.dp)
                        .clip(CircleShape)
                        .clickable { menu = true },
                    contentAlignment = Alignment.Center,
                ) {
                    Box(
                        Modifier
                            .size(34.dp)
                            .clip(CircleShape)
                            .background(p.surface0),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(Icons.Default.MoreVert, contentDescription = "More for ${c.name}", tint = p.subtext, modifier = Modifier.size(18.dp))
                    }
                }
                DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                    DropdownMenuItem(text = { Text("Connect") }, onClick = { menu = false; onConnect() })
                    if (canWake) DropdownMenuItem(text = { Text("Wake and connect") }, onClick = { menu = false; onWake() })
                    DropdownMenuItem(text = { Text("Computer settings") }, onClick = { menu = false; onSettings() })
                    DropdownMenuItem(text = { Text("Forget…", color = p.red) }, onClick = { menu = false; onForget() })
                }
            }
        }
    }
}

/** A computer seen on this network that this device isn't paired with: Pair goes through the usual pairing. */
@Composable
private fun NearbyRow(f: Found, onPair: () -> Unit) {
    val p = LocalRmPalette.current
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(enabled = f.address != null, onClick = onPair)
            .padding(horizontal = 14.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Box(
            Modifier
                .size(38.dp)
                .clip(RoundedCornerShape(11.dp))
                .background(p.surface0),
            contentAlignment = Alignment.Center,
        ) {
            Text(f.name.trim().take(1).uppercase(), fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = p.accent)
        }
        Column(Modifier.weight(1f)) {
            Text(f.name, fontSize = 14.sp, fontWeight = FontWeight.Medium, color = p.text, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Text(
                listOfNotNull(f.osLine.ifEmpty { null }, f.address ?: "Finding its address…").joinToString(" · "),
                fontSize = 12.sp,
                color = p.muted,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Box(
            Modifier
                .heightIn(min = 48.dp)
                .clip(CircleShape)
                .clickable(enabled = f.address != null, onClick = onPair),
            contentAlignment = Alignment.Center,
        ) {
            Box(
                Modifier
                    .clip(CircleShape)
                    .background(p.surface0)
                    .border(1.dp, p.borderStrong, CircleShape)
                    .padding(horizontal = 13.dp, vertical = 6.dp),
            ) {
                Text("Pair", fontSize = 12.sp, fontWeight = FontWeight.Medium, color = if (f.address != null) p.text else p.muted)
            }
        }
    }
}

/** The dot of a computer seen on this network (kept for TV/compatibility). */
val OnlineGreen = Color(0xFF7FD08A)

@Composable
fun ForgetDialog(model: AppModel, c: Computer, onDone: () -> Unit, after: () -> Unit = {}) {
    val p = LocalRmPalette.current
    AlertDialog(
        onDismissRequest = onDone,
        containerColor = p.card,
        title = { Text("Forget ${c.name}?", color = p.text) },
        text = { Text("Its key is removed from this ${model.session.deviceKind}, so connecting again needs pairing again. Revoke this ${model.session.deviceKind} on the computer too.", color = p.subtext) },
        confirmButton = {
            TextButton(onClick = { model.store.forget(c); onDone(); after() }) { Text("Forget", color = p.red) }
        },
        dismissButton = { TextButton(onClick = onDone) { Text("Cancel", color = p.subtext) } },
    )
}
