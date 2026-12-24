package com.ruxn.remoteman

import android.view.Surface

/** The Rust side (crates/remoteman-android): the connection, and the decoder drawing into [Surface]. */
object Core {
    init {
        System.loadLibrary("remoteman_android")
    }

    /** Called on the core's threads, never the main one. */
    interface Listener {
        /** How far connecting has got: 0 looking the host up, 1 reaching it, 2 hello, 3 the display. */
        fun onStage(stage: Int)
        /** This device is new to the host: its owner confirms there, comparing [code]. */
        fun onPairing(code: String, seconds: Int)
        /** The picture is (re)starting in this format. */
        fun onStream(description: String, width: Int, height: Int)
        /** The connection is over, or never started. */
        fun onClosed(reason: String)
        /**
         * The host wants a code from its owner's authenticator app before the picture starts:
         * answer with [secondFactor]. [left] is -1 when first asked, else the tries left after a
         * wrong code.
         */
        fun onSecondFactor(left: Int) {}
        /**
         * Vibration feedback for virtual controller [pad] (0..3): [large] low-frequency motor
         * (0..255) and [small] high-frequency motor (0..255).
         */
        fun onRumble(pad: Int, large: Int, small: Int) {}
    }

    /** Blocks until the host answers: call it off the main thread. 0 when it failed (after onClosed). */
    external fun connect(
        host: String, stateDir: String, name: String, pair: Boolean,
        width: Int, height: Int, scale: Float, refresh: Int,
        decoders: String,
        /** 0 an extra display, 1 the main display, 2 the only display, 3 mirror the computer's screen. */
        placement: Int,
        surface: Surface, listener: Listener,
    ): Long

    /** Same as [connect] with optional self-hosted WAN relay parameters and expected host key pin. */
    external fun connectWithRelay(
        host: String, stateDir: String, name: String, pair: Boolean,
        width: Int, height: Int, scale: Float, refresh: Int,
        decoders: String,
        placement: Int,
        surface: Surface, listener: Listener,
        relayAddr: String?, relayTls: String?, relayTlsFp: String?,
        relayToken: String?, expectFp: String?,
    ): Long

    /** Active transport path: 0 unknown, 1 direct, 2 relayed UDP, 3 relayed TLS. */
    external fun connectionPath(handle: Long): Int

    external fun close(handle: Long)

    /**
     * [lost, keyframes asked for, round trip µs, decoded, dropped, age at the screen µs or -1,
     * host bitrate in bits/s (0 if unknown), host capture/encode latency µs (0 if unknown)].
     */
    external fun stats(handle: Long): IntArray?

    /**
     * Null when not connected, else
     * [repaired, nack_repaired, reorder_saved, max_datagram_size, rtt_p95_us, rtt_jitter_us,
     * freeze_ms_total, estimated_bps].
     */
    external fun wanStats(handle: Long): LongArray?

    /** "name\tos\tfingerprint". */
    external fun host(handle: Long): String?

    /** phase 0 down, 1 move, 2 up; x and y fractions of the display. */
    external fun touch(handle: Long, phase: Int, slot: Int, x: Float, y: Float)
    external fun pointerTo(handle: Long, x: Float, y: Float)
    /** Relative pointer movement in display pixels (captured mouse; uses QUIC input datagrams). */
    external fun pointerBy(handle: Long, dx: Float, dy: Float)
    /** Captured 3D FPS relative mouse motion routed through `WanPointerCoalescer` -> `pointer_by_fps`. */
    external fun pointerByFps(handle: Long, dx: Float, dy: Float)
    /** 0 left, 1 right, 2 middle. */
    external fun button(handle: Long, button: Int, down: Boolean)
    /** A USB HID usage, page 7. */
    external fun key(handle: Long, usage: Int, down: Boolean)
    /** A hardware key by its Linux code (KeyEvent.getScanCode()); false if it has no USB usage. */
    external fun keyLinux(handle: Long, code: Int, down: Boolean): Boolean
    /** The benchmark: play a recording (RMREC1) through the decoder into [surface]; results as JSON. */
    external fun benchSurface(path: String, surface: Surface): String
    /** Let the benchmark's last decoder (and its picture on the surface) go. */
    external fun benchRelease()

    /** Decode [mime] with the decoder called [name] (see [Decoders.choose]). */
    external fun useDecoder(mime: String, name: String)
    /** Decode [mime] at [depth] bits (8 or 10) with the decoder called [name]. */
    external fun useDecoderDepth(mime: String, depth: Int, name: String)

    /** Whether the host supports live in-place display/codec reconfiguration. */
    external fun hasConfigure(handle: Long): Boolean
    /**
     * Reconfigure display and/or decoder preferences in place. Pass `width <= 0` to keep the
     * current display, or empty `decoders` to keep the current codecs.
     */
    external fun configure(
        handle: Long,
        width: Int, height: Int, scale: Float, refresh: Int, placement: Int,
        decoders: String,
    ): Boolean

    /**
     * Toggle Gaming Mode 2.0 live via `Message::Configure`: prefers AV1 4:2:0 and 8-bit SDR when
     * supported, clamps WAN bitrate, and optionally downscales high-DPI screens to 1080p on WAN;
     * restores original display, decoders, and bitrate cap cleanly when [on] is false.
     */
    external fun setGamingMode(
        handle: Long,
        on: Boolean,
        width: Int,
        height: Int,
        refresh: Int,
        currentBitrate: Int,
    ): Boolean

    /**
     * Report Android `Choreographer` display Vsync timing (`System.nanoTime()` nanoseconds) onto
     * the host session clock so the host capture loop can phase-lock to scanout (`vsync_phase_v1`).
     */
    external fun sendVsyncPhase(handle: Long, nextVsyncNanos: Long, periodMicros: Int): Boolean

    /** Typed text (the on-screen keyboard). */
    external fun text(handle: Long, text: String)

    /** The answer to [Listener.onSecondFactor]; with [remember] the host stops asking this device for a while. */
    external fun secondFactor(handle: Long, code: String, remember: Boolean)

    /** Why the host ended the session: 3 it no longer trusts this device (pair again); -1 it wasn't the host. */
    external fun closeCode(handle: Long): Int

    /** Throw this device's key for [host] away: 1 it was known, 0 it wasn't, -1 it failed. */
    external fun forgetHost(stateDir: String, host: String): Int

    /** Whether this device has paired with [host]. */
    external fun knowsHost(stateDir: String, host: String): Boolean

    /** Move a paired host's key from [oldHost] to [newHost]: 1 moved, 0 wasn't known, -1 failed. */
    external fun renameHost(stateDir: String, oldHost: String, newHost: String): Int

    /** Store a validated 64-hex host certificate fingerprint for [host]: 1 saved, 0 invalid, -1 failed. */
    external fun pinHost(stateDir: String, host: String, fingerprint: String): Int

    /** Confirmed 64-hex certificate fingerprint for [host], or null if unknown. */
    external fun hostPin(stateDir: String, host: String): String?

    /** Display pixels; positive dy moves towards the end of a document. */
    external fun scroll(handle: Long, dx: Float, dy: Float)

    /** Ask the computer for its sound and play it (through AAudio, in Rust), or stop. */
    external fun sound(handle: Long, on: Boolean)
    /** Another app has the sound for now: play silence meanwhile. */
    external fun soundMuted(handle: Long, muted: Boolean)
    /**
     * Null when no sound plays, else [played, concealed, late, skipped, µs held in the playout
     * buffer, µs from AAudio to the ear (-1 not known), underruns, AAudio buffer frames, burst
     * frames, 1 if exclusive and low-latency, loudest sample since the last call in thousandths,
     * playout depth in frames of 10 ms, packets recovered via RED].
     */
    external fun soundStats(handle: Long): LongArray?

    /** Whether the computer can send its sound. */
    external fun hasSound(handle: Long): Boolean
    /** Whether the computer takes game controllers. */
    external fun hasGamepad(handle: Long): Boolean
    /**
     * One controller's whole state: [pad] 0 to 3, [buttons] in XInput's bits, triggers 0 to 1,
     * sticks -1 to 1 with right and up positive. [connected] false: the controller is gone.
     */
    external fun gamepad(handle: Long, pad: Int, connected: Boolean, buttons: Int, lt: Float, rt: Float, lx: Float, ly: Float, rx: Float, ry: Float)
}
