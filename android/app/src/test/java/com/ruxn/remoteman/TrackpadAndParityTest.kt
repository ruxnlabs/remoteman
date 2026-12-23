package com.ruxn.remoteman

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TrackpadAndParityTest {
    @Test
    fun singleFingerDragMovesPointerRelativeAndClamps() {
        val pad = TrackpadState(pointerSpeed = 1.0f)
        assertEquals(0.5f, pad.x, 1e-4f)
        assertEquals(0.5f, pad.y, 1e-4f)

        pad.down(0, 100f, 100f, 1000L)
        val moved = pad.move(listOf(Triple(0, 200f, 150f)), 400f, 200f)
        assertEquals(listOf(TrackpadAction.PointerTo(0.75f, 0.75f)), moved)

        // Clamps cleanly at edges.
        val clamped = pad.move(listOf(Triple(0, 1000f, -500f)), 400f, 200f)
        assertEquals(listOf(TrackpadAction.PointerTo(1.0f, 0.0f)), clamped)

        // Lifting after a long drag does not synthesize a click.
        val up = pad.up(0, 1100L)
        assertTrue(up.isEmpty())
    }

    @Test
    fun singleTapClicksLeftAndDoubleTapHoldDrags() {
        val pad = TrackpadState(tapMaxMs = 300L, doubleTapDragMs = 300L, tapMaxTravelPx = 24f)
        pad.down(0, 50f, 50f, 100L)
        val click = pad.up(0, 180L)
        assertEquals(
            listOf(
                TrackpadAction.PointerTo(0.5f, 0.5f),
                TrackpadAction.Button(0, true),
                TrackpadAction.Button(0, false),
                TrackpadAction.HapticClick,
            ),
            click,
        )

        // Second finger down within 300 ms starts a drag (left button held).
        val dragStart = pad.down(1, 52f, 52f, 320L)
        assertEquals(listOf(TrackpadAction.Button(0, true)), dragStart)

        val dragMove = pad.move(listOf(Triple(1, 92f, 52f)), 400f, 400f)
        assertTrue(dragMove.single() is TrackpadAction.PointerTo)

        val dragEnd = pad.up(1, 700L)
        assertEquals(listOf(TrackpadAction.Button(0, false)), dragEnd)
    }

    @Test
    fun twoFingerTapRightClicksAndTwoFingerDragScrolls() {
        val pad = TrackpadState(scrollScale = 1.0f)
        pad.down(0, 100f, 100f, 1000L)
        pad.down(1, 140f, 100f, 1020L)
        assertTrue(pad.up(0, 1120L).isEmpty())
        val rightClick = pad.up(1, 1130L)
        assertEquals(
            listOf(
                TrackpadAction.PointerTo(0.5f, 0.5f),
                TrackpadAction.Button(1, true),
                TrackpadAction.Button(1, false),
                TrackpadAction.HapticClick,
            ),
            rightClick,
        )

        // Two-finger drag emits scroll instead of pointer movement.
        pad.down(0, 100f, 100f, 2000L)
        pad.down(1, 140f, 100f, 2010L)
        val scroll = pad.move(listOf(Triple(0, 100f, 140f), Triple(1, 140f, 140f)), 400f, 400f)
        assertEquals(listOf(TrackpadAction.Scroll(-0.0f, -40f)), scroll)
    }

    @Test
    fun codecPreferenceAndEightBitFallbackOrder() {
        // Full 10-bit + 8-bit hardware device: Auto prefers AV1 then HEVC, 10-bit before 8-bit.
        assertEquals(
            listOf("av1", "av1-8", "hevc", "hevc-8"),
            Decoders.buildList(CodecChoice.Auto, av1Ten = true, av1Eight = true, hevcTen = true, hevcEight = true),
        )
        // HEVC selected explicitly.
        assertEquals(
            listOf("hevc", "hevc-8"),
            Decoders.buildList(CodecChoice.Hevc, av1Ten = true, av1Eight = true, hevcTen = true, hevcEight = true),
        )
        // AV1 selected on a device with only 8-bit HEVC falls back cleanly rather than sending empty.
        assertEquals(
            listOf("hevc-8"),
            Decoders.buildList(CodecChoice.Av1, av1Ten = false, av1Eight = false, hevcTen = false, hevcEight = true),
        )
        // 8-bit-only device still advertises 8-bit codecs.
        assertEquals(
            listOf("av1-8", "hevc-8"),
            Decoders.buildList(CodecChoice.Auto, av1Ten = false, av1Eight = true, hevcTen = false, hevcEight = true),
        )
    }

    @Test
    fun rumbleClampsToByteRange() {
        assertEquals(0 to 0, Gamepads.clampRumble(-10, -1))
        assertEquals(128 to 255, Gamepads.clampRumble(128, 300))
    }

    @Test
    fun wanTelemetrySnapshotLabelsFormatCleanly() {
        val empty = StatsSnapshot()
        assertFalse(empty.hasWanTelemetry)
        assertEquals("–", empty.wanRttP95Label)
        assertEquals("–", empty.wanJitterLabel)
        assertEquals("–", empty.wanP95JitterLabel)
        assertEquals("0/0", empty.wanRecoveryLabel)
        assertEquals("–", empty.wanEstBpsLabel)
        assertEquals("0 ms", empty.wanFreezeLabel)

        val live = StatsSnapshot(
            wanRepaired = 10L,
            wanNackRepaired = 3L,
            wanReorderSaved = 5L,
            wanMaxDatagram = 1200L,
            wanRttP95Us = 32_500L,
            wanJitterUs = 2_400L,
            wanFreezeMs = 18L,
            wanEstimatedBps = 28_500_000L,
            gamingActive = true,
        )
        assertTrue(live.hasWanTelemetry)
        assertEquals("32.5 ms", live.wanRttP95Label)
        assertEquals("2.4 ms", live.wanJitterLabel)
        assertEquals("32.5/2.4", live.wanP95JitterLabel)
        assertEquals("13/5", live.wanRecoveryLabel)
        assertEquals("28.5 Mb/s", live.wanEstBpsLabel)
        assertEquals("18 ms", live.wanFreezeLabel)
    }
}
