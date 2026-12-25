package com.ruxn.remoteman.phone

import android.Manifest
import android.content.pm.PackageManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.view.LifecycleCameraController
import androidx.camera.view.PreviewView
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
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.LuminanceSource
import com.google.zxing.MultiFormatReader
import com.google.zxing.NotFoundException
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.ruxn.remoteman.AppModel
import com.ruxn.remoteman.LocalRmPalette
import com.ruxn.remoteman.PairLink

/** The camera, reading the computer's pairing code (its QR code in "Pair a Device"). */
@Composable
fun ScanScreen(model: AppModel) {
    val p = LocalRmPalette.current
    val ctx = LocalContext.current
    var allowed by remember { mutableStateOf(ContextCompat.checkSelfPermission(ctx, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) }
    var refused by remember { mutableStateOf(false) }
    var note by remember { mutableStateOf<String?>(null) }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { ok -> allowed = ok; refused = !ok }
    // The camera is asked for here, when the person wants to scan.
    LaunchedEffect(Unit) { if (!allowed) ask.launch(Manifest.permission.CAMERA) }
    Column(
        Modifier
            .fillMaxSize()
            .background(p.base)
            .statusBarsPadding()
            .navigationBarsPadding(),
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
            Text("Scan pairing code", fontSize = 20.sp, fontWeight = FontWeight.SemiBold, color = p.text)
        }
        Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
            when {
                allowed -> {
                    Camera { text ->
                        val link = PairLink.parse(text)
                        if (link != null) model.pairLink(link) else note = "That isn't a remoteman pairing code. On the computer, open remoteman's \"Pair a Device\"."
                    }
                    Box(Modifier.size(240.dp).border(2.dp, Color.White.copy(alpha = 0.85f), RoundedCornerShape(18.dp)))
                    Box(
                        Modifier
                            .align(Alignment.BottomCenter)
                            .padding(20.dp)
                            .clip(RoundedCornerShape(16.dp))
                            .background(p.glassBg)
                            .border(1.dp, p.glassBorder, RoundedCornerShape(16.dp))
                            .padding(horizontal = 16.dp, vertical = 12.dp),
                    ) {
                        Text(
                            note ?: "Point the camera at the code on the computer's screen.",
                            color = p.glassText,
                            fontSize = 13.sp,
                            textAlign = TextAlign.Center,
                        )
                    }
                }
                else -> Column(
                    Modifier
                        .padding(24.dp)
                        .widthIn(max = 420.dp)
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(18.dp))
                        .background(p.card)
                        .border(1.dp, p.border, RoundedCornerShape(18.dp))
                        .padding(24.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    Text(
                        if (refused) "remoteman isn't allowed to use the camera. Allow it in Settings, Apps, remoteman, Permissions, or add the computer by its address."
                        else "remoteman uses the camera only to read the pairing code.",
                        fontSize = 14.sp,
                        color = p.subtext,
                        textAlign = TextAlign.Center,
                    )
                    Button(
                        onClick = { ask.launch(Manifest.permission.CAMERA) },
                        modifier = Modifier.heightIn(min = 48.dp),
                        shape = CircleShape,
                        colors = ButtonDefaults.buttonColors(containerColor = p.accent, contentColor = p.onAccent),
                    ) { Text("Allow the camera", fontWeight = FontWeight.SemiBold) }
                }
            }
        }
    }
}

/** The camera's picture, with ZXing reading QR codes in it; [onCode] gets each new one's text. */
@Composable
private fun Camera(onCode: (String) -> Unit) {
    val ctx = LocalContext.current
    val owner = LocalLifecycleOwner.current
    val controller = remember { LifecycleCameraController(ctx) }
    var last by remember { mutableStateOf<String?>(null) }
    DisposableEffect(owner) {
        val main = ContextCompat.getMainExecutor(ctx)
        val work = java.util.concurrent.Executors.newSingleThreadExecutor()
        val reader = QrReader()
        // Only the newest picture is looked at; the camera drops the ones that come meanwhile.
        controller.imageAnalysisBackpressureStrategy = ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST
        controller.setImageAnalysisAnalyzer(work) { image ->
            val text = image.use { reader.read(it) }
            if (text != null) main.execute { if (text != last) { last = text; onCode(text) } }
        }
        controller.bindToLifecycle(owner)
        onDispose {
            controller.clearImageAnalysisAnalyzer()
            controller.unbind()
            work.shutdown()
        }
    }
    AndroidView(
        modifier = Modifier.fillMaxSize().background(Color.Black),
        factory = { c -> PreviewView(c).apply { this.controller = controller } },
    )
}

/**
 * QR codes from the camera's pictures with ZXing: the picture's brightness plane is all a QR
 * reader needs, and a QR code reads the same at any rotation. A code shown light on dark (a
 * dark theme) is tried inverted too.
 */
internal class QrReader {
    private val reader = MultiFormatReader().apply {
        setHints(mapOf(DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE), DecodeHintType.TRY_HARDER to true))
    }
    private var buffer = ByteArray(0)

    fun read(image: ImageProxy): String? {
        val plane = image.planes[0]
        val rowStride = plane.rowStride
        val height = image.height
        val size = rowStride * height
        if (buffer.size != size) buffer = ByteArray(size)
        val bytes = plane.buffer.duplicate()
        bytes.rewind()
        // The last row can be shorter than the stride: what's missing stays as it was.
        bytes.get(buffer, 0, minOf(size, bytes.remaining()))
        return read(PlanarYUVLuminanceSource(buffer, rowStride, height, 0, 0, image.width, height, false))
    }

    fun read(source: LuminanceSource): String? {
        for (s in listOf(source, source.invert())) {
            try {
                return reader.decodeWithState(BinaryBitmap(HybridBinarizer(s))).text
            } catch (_: NotFoundException) {
            } catch (_: ReaderException) {
            } finally {
                reader.reset()
            }
        }
        return null
    }
}
