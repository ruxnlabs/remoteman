package com.ruxn.remoteman

import android.content.pm.PackageManager
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.v2.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

/**
 * On-device instrumentation smoke suite for emulators, physical devices, and Firebase Test Lab
 * (`gcloud firebase test android run --type=instrumentation`):
 * - Verifies `libremoteman_android.so` loads cleanly for the device ABI (including 16 KB page
 *   alignment on Android 15+) and all new JNI entrypoints resolve.
 * - Verifies real hardware/fallback MediaCodec probing (10-bit and 8-bit AV1/HEVC).
 * - Walks the redesigned Phone or TV screens and exercises new settings toggles.
 */
@RunWith(AndroidJUnit4::class)
class RemotemanInstrumentationTest {
    @get:Rule
    val rule = createAndroidComposeRule<MainActivity>()

    @Test
    fun jniNativeLibraryAndNewExportsWork() {
        val ctx = InstrumentationRegistry.getInstrumentation().targetContext
        val dir = ctx.filesDir.absolutePath
        assertFalse(Core.knowsHost(dir, "127.0.0.1:7799"))
        assertTrue(Core.forgetHost(dir, "127.0.0.1:7799") >= 0)
        // New JNI exports must resolve cleanly and safely guard handle == 0L.
        assertFalse(Core.hasConfigure(0L))
        assertFalse(Core.configure(0L, 1280, 720, 1f, 60, 3, "av1,hevc-8"))
        assertFalse(Core.setGamingMode(0L, true, 1920, 1080, 60, 0))
        assertFalse(Core.sendVsyncPhase(0L, 1_000_000L, 16_667))
        assertNull(Core.wanStats(0L))
        Core.pointerBy(0L, 4f, -3f)
        Core.pointerByFps(0L, 4f, -3f)
        Core.useDecoderDepth("video/hevc", 8, "c2.android.hevc.decoder")
    }

    @Test
    fun decodersProbeDeviceCodecsWithoutCrashing() {
        val caps = Decoders.capabilities()
        assertTrue("Expected 4 codec/depth capability entries", caps.size == 4)
        Decoders.choose()
        assertNotNull(Decoders.list(CodecChoice.Auto))
        assertNotNull(Decoders.list(CodecChoice.Hevc))
        assertNotNull(Decoders.list(CodecChoice.Av1))
        assertTrue(Decoders.describe().isNotEmpty())
    }

    @Test
    fun mainScreensAndSettingsNavigateCleanly() {
        val ctx = InstrumentationRegistry.getInstrumentation().targetContext
        val isTv = ctx.packageManager.hasSystemFeature(PackageManager.FEATURE_LEANBACK)
        if (isTv) {
            rule.onNodeWithText("remoteman").assertIsDisplayed()
            rule.onNodeWithText("Settings").performClick()
            rule.onNodeWithText("Video codec").assertIsDisplayed()
            rule.onNodeWithText("Mouse pointer capture").assertIsDisplayed()
            rule.onNodeWithText("Controller rumble").assertIsDisplayed()
        } else {
            rule.onNodeWithText("Computers").assertIsDisplayed()
            rule.onNodeWithContentDescription("Settings").performClick()
            rule.onNodeWithText("Video codec").assertIsDisplayed()
            rule.onNodeWithText("Touch mode").assertIsDisplayed()
            rule.onNodeWithText("Mouse pointer capture").assertIsDisplayed()
            rule.onNodeWithText("Controller rumble").assertIsDisplayed()

            // Toggle Mouse pointer capture on and off and confirm Prefs updates.
            val prefs = Prefs(ctx)
            val before = prefs.pointerCapture
            rule.onNodeWithText("Mouse pointer capture").performClick()
            rule.waitForIdle()
            assertTrue(Prefs(ctx).pointerCapture != before)
            rule.onNodeWithText("Mouse pointer capture").performClick()
            rule.waitForIdle()

            // Return to Computers and open Pair screen.
            rule.onNodeWithContentDescription("Back").performClick()
            rule.onNodeWithText("Pair").performClick()
            rule.onNodeWithText("Pair a computer").assertIsDisplayed()
            rule.onNodeWithText("Scan QR code").assertIsDisplayed()
        }
    }
}
