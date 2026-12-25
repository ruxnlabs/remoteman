package com.ruxn.remoteman.phone

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.ruxn.remoteman.AppModel
import com.ruxn.remoteman.Decoders
import com.ruxn.remoteman.LocalRmPalette
import com.ruxn.remoteman.Screen

/**
 * "Add a computer": scan its pairing code, or type its address. The first connection pairs,
 * while the computer is in pairing mode and its owner confirms there.
 */
@Composable
fun AddScreen(model: AppModel) {
    val p = LocalRmPalette.current
    var address by rememberSaveable { mutableStateOfDefault() }
    var name by rememberSaveable { androidx.compose.runtime.mutableStateOf("") }
    var hostKey by rememberSaveable { androidx.compose.runtime.mutableStateOf("") }
    val ok = address.isNotBlank()
    val add = { if (ok) model.add(name, address, hostKey.ifBlank { null }) }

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
            Modifier.widthIn(max = 640.dp).fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp),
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
            Text("Pair a computer", fontSize = 20.sp, fontWeight = FontWeight.SemiBold, color = p.text)
        }

        Column(
            Modifier
                .widthIn(max = 640.dp)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            // QR card
            Column(
                Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(18.dp))
                    .background(p.card)
                    .border(1.dp, p.border, RoundedCornerShape(18.dp))
                    .padding(18.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Text("Scan pairing QR code", fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = p.text)
                Text(
                    "On your computer, open remoteman's \"Pair a Device\". Its QR code carries the address and key.",
                    fontSize = 13.sp,
                    color = p.muted,
                )
                Box(
                    Modifier
                        .heightIn(min = 48.dp)
                        .clip(CircleShape)
                        .clickable { model.push(Screen.Scan) },
                    contentAlignment = Alignment.Center,
                ) {
                    Box(
                        Modifier
                            .clip(CircleShape)
                            .background(p.accentBg)
                            .border(1.dp, p.accent.copy(alpha = 0.4f), CircleShape)
                            .padding(horizontal = 18.dp, vertical = 10.dp),
                    ) {
                        Text("Scan QR code", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = p.accent)
                    }
                }
            }

            // Address card
            Column(
                Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(18.dp))
                    .background(p.card)
                    .border(1.dp, p.border, RoundedCornerShape(18.dp))
                    .padding(18.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Text("Or add by address", fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = p.text)
                Text(
                    "Start remoteman on the computer with pairing on. The first connection pairs this ${model.session.deviceKind}.",
                    fontSize = 13.sp,
                    color = p.muted,
                )
                OutlinedTextField(
                    value = address,
                    onValueChange = { address = it },
                    label = { Text("Address") },
                    placeholder = { Text("my-pc or 192.168.1.20") },
                    supportingText = { Text("Hostname or IP on your network. Add :port if it isn't 7791.") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(14.dp),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, autoCorrectEnabled = false, capitalization = KeyboardCapitalization.None, imeAction = ImeAction.Next),
                )
                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it },
                    label = { Text("Name (optional)") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(14.dp),
                    keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Words, imeAction = ImeAction.Next),
                )
                OutlinedTextField(
                    value = hostKey,
                    onValueChange = { hostKey = it },
                    label = { Text("Host key (optional, for WAN)") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(14.dp),
                    keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, capitalization = KeyboardCapitalization.None, imeAction = ImeAction.Go),
                    keyboardActions = KeyboardActions(onGo = { add() }),
                )
                Button(
                    onClick = add,
                    enabled = ok,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                    shape = CircleShape,
                    colors = ButtonDefaults.buttonColors(containerColor = p.accent, contentColor = p.onAccent),
                ) {
                    Text("Pair and connect", fontWeight = FontWeight.SemiBold)
                }
            }
        }
    }
}

/** The emulator's way to this PC's throwaway host; empty on devices. */
fun defaultAddress() = if (Decoders.isEmulator) "10.0.2.2:7799" else ""

private fun mutableStateOfDefault() = androidx.compose.runtime.mutableStateOf(defaultAddress())
