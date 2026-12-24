package com.ruxn.remoteman

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Surface
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

/** What the session screen shows over (or instead of) the picture. */
sealed interface Phase {
    data object Idle : Phase
    /** [stage] as `Core.Listener.onStage`; [code] while the computer's owner confirms a new device. */
    data class Connecting(val stage: Int, val code: String? = null) : Phase
    /** The host wants a code from an authenticator app; [left] tries after a wrong one, or -1. */
    data class SecondFactor(val left: Int) : Phase
    data object Streaming : Phase
    /**
     * Over, or it never started. [mustPairAgain]: the computer no longer trusts this device.
     * [byHost]: the computer ended it. [leftApp]: it ended because this app was left.
     */
    data class Ended(
        val headline: String,
        val reason: String,
        val mustPairAgain: Boolean = false,
        val byHost: Boolean = false,
        val leftApp: Boolean = false,
        /** Another key answered than the one this device paired with: forget it to pair afresh. */
        val keyChanged: Boolean = false,
        /** Connecting again can work (not after a scanned code named another computer). */
        val retry: Boolean = true,
        /** It never answered: it may be asleep, so waking it is offered. */
        val noAnswer: Boolean = false,
    ) : Phase
}

/** The display asked for: pixels, scale and refresh rate. */
data class DisplayRequest(val width: Int, val height: Int, val scale: Float, val refresh: Int)

/** Structured metrics shown in the PC-style 3-column [StatsHudCard]. */
@Immutable
data class StatsSnapshot(
    val fps: Int = 0,
    val decoded: Int = 0,
    val dropped: Int = 0,
    val lost: Int = 0,
    val keyframes: Int = 0,
    val rttUs: Int = 0,
    val ageUs: Int = -1,
    val bitrateBps: Int = 0,
    val hostUs: Int = 0,
    val soundHeldUs: Long = -1L,
    val soundOutUs: Long = -1L,
    val soundRedRecovered: Long = 0L,
    val wanRepaired: Long = 0L,
    val wanNackRepaired: Long = 0L,
    val wanReorderSaved: Long = 0L,
    val wanMaxDatagram: Long = 0L,
    val wanRttP95Us: Long = 0L,
    val wanJitterUs: Long = 0L,
    val wanFreezeMs: Long = 0L,
    val wanEstimatedBps: Long = 0L,
    val gamingActive: Boolean = false,
    val connectionPath: ConnectionPath = ConnectionPath.Unknown,
) {
    val fpsLabel: String get() = if (decoded > 0) "$fps" else "–"
    val ageLabel: String get() = if (ageUs >= 0) "%.1f ms".format(ageUs / 1000.0) else "–"
    val rttLabel: String get() = if (rttUs > 0) "%.1f ms".format(rttUs / 1000.0) else "–"
    val bitrateLabel: String get() = if (bitrateBps > 0) "%.1f Mb/s".format(bitrateBps / 1_000_000.0) else "–"
    val soundLabel: String get() = if (soundHeldUs >= 0) "%.0f ms".format(soundHeldUs / 1000.0) else "Off"
    val wanRttP95Label: String get() = if (wanRttP95Us > 0L) "%.1f ms".format(wanRttP95Us / 1000.0) else "–"
    val wanJitterLabel: String get() = if (wanJitterUs > 0L) "%.1f ms".format(wanJitterUs / 1000.0) else "–"
    val wanP95JitterLabel: String
        get() = if (wanRttP95Us > 0L) "%.1f/%.1f".format(wanRttP95Us / 1000.0, wanJitterUs / 1000.0) else "–"
    val wanRecoveryLabel: String get() = "${wanRepaired + wanNackRepaired}/$wanReorderSaved"
    val wanEstBpsLabel: String get() = if (wanEstimatedBps > 0L) "%.1f Mb/s".format(wanEstimatedBps / 1_000_000.0) else "–"
    val wanFreezeLabel: String get() = "${wanFreezeMs} ms"
    val hasWanTelemetry: Boolean
        get() = wanRttP95Us > 0L || wanJitterUs > 0L || wanRepaired > 0L || wanNackRepaired > 0L ||
            wanReorderSaved > 0L || wanEstimatedBps > 0L || wanFreezeMs > 0L || wanMaxDatagram > 0L
}

/**
 * One connection at a time: connecting (with pairing and the second factor), the picture, and
 * the end. Its state is Compose state, changed on the main thread only; the core's callbacks
 * are posted there, and dropped when they belong to a connection that's been left.
 */
class Session(private val store: ComputerStore, private val stateDir: String, private val device: String, context: Context) {
    private val main = Handler(Looper.getMainLooper())
    private val audio = context.getSystemService(AudioManager::class.java)

    /** Whether the computer's sound is wanted (the setting); applied to the live connection. */
    var soundWanted = true
        set(v) { field = v; applySound() }
    /** The computer's sound plays now. */
    var soundOn by mutableStateOf(false)
        private set
    /** The computer connected to can send its sound (the switch shows only then). */
    var soundOffered by mutableStateOf(false)
        private set
    /** Whether Gaming Mode 2.0 is wanted (the setting); applied to the live connection. */
    var gamingWanted = false
        set(v) { field = v; applyGamingMode() }
    /** Gaming Mode 2.0 is currently active on the live connection. */
    var gamingOn by mutableStateOf(false)
        private set
    /** Whether the host supports live `configure` (Gaming Mode and in-place switches). */
    var configureOffered by mutableStateOf(false)
        private set
    /** The controllers held here, as the computer's. */
    val gamepads = Gamepads()

    /**
     * Sound focus, as a game asks for it: another app's sound (a call, an alarm, a voice
     * assistant) takes it for a while, and the computer's is silent meanwhile. Short sounds
     * that only duck others (a notification) leave it playing; the system ducks it itself.
     */
    private val focus = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
        .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_GAME).setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build())
        .setWillPauseWhenDucked(false)
        .setOnAudioFocusChangeListener({ change ->
            val h = handle
            if (h == 0L) return@setOnAudioFocusChangeListener
            when (change) {
                AudioManager.AUDIOFOCUS_GAIN -> Core.soundMuted(h, false)
                AudioManager.AUDIOFOCUS_LOSS, AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> Core.soundMuted(h, true)
            }
            Log.i(TAG, "sound focus: $change")
        }, main)
        .build()

    var computer by mutableStateOf<Computer?>(null)
        private set
    var phase by mutableStateOf<Phase>(Phase.Idle)
        private set
    /** "AV1 4:2:0 10-bit, 1280×720 at 60 Hz". */
    var stream by mutableStateOf("")
        private set
    var streamSize by mutableStateOf(0 to 0)
        private set
    var stats by mutableStateOf("")
        private set
    var snapshot by mutableStateOf(StatsSnapshot())
        private set

    /** The display and codec last sent to the host (for detecting settled rotation/resize changes). */
    var sentDisplay: DisplayRequest? = null
        private set
    var sentPlacement: Placement? = null
        private set
    var sentCodec: CodecChoice = CodecChoice.Auto
        private set
    var globalRelay: RelayConfig = RelayConfig()

    /** The live connection's handle (0 none); main thread only. */
    var handle by mutableStateOf(0L)
        private set
    /** Bumped whenever a connection is started or left: callbacks of older ones are ignored. */
    private var generation = 0
    private var lastDecoded = 0

    val active: Boolean get() = phase !is Phase.Idle && phase !is Phase.Ended

    /** Start connecting to [c], the picture going to [surface]. */
    fun start(c: Computer, surface: Surface, display: DisplayRequest, placement: Placement, codec: CodecChoice = CodecChoice.Auto) {
        stop()
        val gen = ++generation
        computer = c
        phase = Phase.Connecting(0)
        stream = ""
        streamSize = 0 to 0
        stats = ""
        snapshot = StatsSnapshot()
        lastDecoded = 0
        sentDisplay = display
        sentPlacement = placement
        sentCodec = codec
        val decoders = Decoders.list(codec)
        Decoders.choose()
        val listener = Conn(gen)
        val relay = RelayConfig.effective(c.relayConfig, globalRelay)
        Thread {
            val fp = c.fingerprint
            if (c.paired && c.expect.isNullOrEmpty() && !fp.isNullOrEmpty() && !Core.knowsHost(stateDir, c.address)) {
                Core.pinHost(stateDir, c.address, fp)
            }
            Log.i(TAG, "connecting to ${c.address} as ${display.width}x${display.height} at ${display.refresh} Hz, scale ${display.scale}, $placement, decoders $decoders, relay=${relay != null}")
            val h = Core.connectWithRelay(
                c.address, stateDir, device, true, display.width, display.height, display.scale, display.refresh,
                decoders, placement.core, surface, listener,
                relay?.addr, relay?.tlsAddr, relay?.tlsCertFp, relay?.token, c.expect,
            )
            main.post { connected(gen, h) }
        }.start()
    }

    /**
     * Ask the host to change display size/rate/placement and/or codec in place without dropping the
     * session. Returns false if the host doesn't advertise `configure` or isn't connected.
     */
    fun reconfigure(display: DisplayRequest?, placement: Placement?, codec: CodecChoice?): Boolean {
        val h = handle
        if (h == 0L || !Core.hasConfigure(h)) return false
        val d = display
        val p = placement ?: sentPlacement ?: Placement.Mirror
        val decoders = codec?.let {
            Decoders.choose()
            Decoders.list(it)
        }.orEmpty()
        val ok = Core.configure(
            h,
            d?.width ?: 0,
            d?.height ?: 0,
            d?.scale ?: 1f,
            d?.refresh ?: 0,
            p.core,
            decoders,
        )
        if (ok) {
            if (d != null) {
                sentDisplay = d
                sentPlacement = p
            }
            if (codec != null) sentCodec = codec
            Log.i(TAG, "reconfigured: display=$d placement=$p decoders=$decoders")
        }
        return ok
    }

    /**
     * Toggle Gaming Mode 2.0 live via `Core.setGamingMode` (AV1-first, 8-bit SDR when supported,
     * WAN bitrate cap clamp, optional 1080p downscale on high-DPI displays over WAN; restores
     * original settings cleanly on `on == false`).
     */
    fun setGamingMode(on: Boolean, displayOverride: DisplayRequest? = null, currentBitrate: Int = 0): Boolean {
        val h = handle
        if (h == 0L || !Core.hasConfigure(h)) return false
        val d = displayOverride ?: sentDisplay
        val ok = Core.setGamingMode(
            h,
            on,
            d?.width ?: 0,
            d?.height ?: 0,
            d?.refresh ?: 0,
            currentBitrate,
        )
        if (ok) {
            gamingOn = on
            if (displayOverride != null) sentDisplay = displayOverride
            Log.i(TAG, "gaming mode ${if (on) "on" else "off"} (base=${d?.width ?: 0}x${d?.height ?: 0}@${d?.refresh ?: 0})")
        }
        return ok
    }

    private fun applyGamingMode() {
        val h = handle
        configureOffered = h != 0L && Core.hasConfigure(h)
        if (h == 0L || !configureOffered) {
            gamingOn = false
            return
        }
        val want = gamingWanted
        if (want != gamingOn) {
            setGamingMode(want)
        }
    }

    private fun connected(gen: Int, h: Long) {
        if (h == 0L) return // onClosed has said why
        if (gen != generation || phase is Phase.Ended) {
            // Left (or ended) while it was connecting.
            Thread { Core.close(h) }.start()
            return
        }
        handle = h
        val c = computer ?: return
        val (name, os, fingerprint) = (Core.host(h) ?: "").split('\t').let { Triple(it.getOrElse(0) { "" }, it.getOrElse(1) { "" }, it.getOrElse(2) { "" }) }
        // Added from a scanned code: any other computer answering at that address is turned away.
        if (!c.expect.isNullOrEmpty() && fingerprint.lowercase() != c.expect) {
            stop()
            // A key kept from before is the computer's own: only a key from this try goes.
            if (!c.paired) Core.forgetHost(stateDir, c.address)
            val kept = c.copy(expect = null)
            store.update(kept)
            computer = kept
            phase = Phase.Ended("This isn't the computer you scanned", "The computer at ${c.address} is not the one whose code you scanned. Nothing was paired.", retry = false)
            return
        }
        val updated = c.copy(
            paired = true,
            lastUsed = System.currentTimeMillis(),
            os = os.ifEmpty { c.os },
            fingerprint = fingerprint.ifEmpty { c.fingerprint },
            name = if (c.name == c.address && name.isNotEmpty()) name else c.name,
            expect = null,
        )
        store.update(updated)
        computer = updated
        if (phase is Phase.Connecting) phase = Phase.Streaming
        gamepads.session(h)
        applySound()
        applyGamingMode()
        tick(gen)
    }

    /** The live connection's sound as [soundWanted] says, with the sound focus to match. */
    private fun applySound() {
        val h = handle
        soundOffered = h != 0L && Core.hasSound(h)
        val on = soundWanted && soundOffered
        if (h != 0L && on != soundOn) Core.sound(h, on)
        if (on && !soundOn) {
            val got = audio.requestAudioFocus(focus)
            Core.soundMuted(h, got != AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
        } else if (!on && soundOn) {
            audio.abandonAudioFocusRequest(focus)
        }
        soundOn = on
    }

    /** This app is in front again: if another app took the sound for good, take it back. */
    fun regainSound() {
        if (!soundOn || handle == 0L) return
        val got = audio.requestAudioFocus(focus)
        Core.soundMuted(handle, got != AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
    }

    /** Leave the connection (or stop connecting). [leftApp]: say so, and offer to connect again. */
    fun stop(leftApp: Boolean = false) {
        generation++
        val h = handle
        gamepads.release()
        handle = 0L
        applySound()
        applyGamingMode()
        gamepads.session(0L)
        if (h != 0L) Thread { Core.close(h) }.start()
        phase = when {
            phase is Phase.Ended -> phase
            leftApp && computer != null && phase !is Phase.Idle ->
                Phase.Ended("Disconnected", "The session ended when you left remoteman.", leftApp = true)
            else -> Phase.Idle
        }
    }

    /** Back to nothing: the session screen is gone. */
    fun reset() {
        stop()
        phase = Phase.Idle
    }

    /** Throw the computer's old key away (it answered with another one), so the next connection pairs. */
    fun forgetKey(c: Computer) {
        Core.forgetHost(stateDir, c.address)
        store.update(c.copy(paired = false))
    }

    fun secondFactor(code: String, remember: Boolean) {
        if (handle != 0L) Core.secondFactor(handle, code, remember)
        phase = Phase.Connecting(3)
    }

    private var soundTicks = 0

    private fun tick(gen: Int) {
        if (gen != generation || handle == 0L) return
        var soundHeld = -1L
        var soundOut = -1L
        var soundRed = 0L
        val sSound = Core.soundStats(handle)
        if (sSound != null) {
            soundHeld = sSound[4]
            soundOut = sSound[5]
            if (sSound.size > 12) soundRed = sSound[12]
        }
        val wStats = Core.wanStats(handle)?.takeIf { it.size >= 8 }
        Core.stats(handle)?.let { s ->
            val decoded = s[3]
            val fps = (decoded - lastDecoded).coerceAtLeast(0)
            lastDecoded = decoded
            val bitrate = if (s.size > 6) s[6] else 0
            val hostUs = if (s.size > 7) s[7] else 0
            snapshot = StatsSnapshot(
                fps = fps,
                decoded = decoded,
                dropped = s[4],
                lost = s[0],
                keyframes = s[1],
                rttUs = s[2],
                ageUs = s[5],
                bitrateBps = bitrate,
                hostUs = hostUs,
                soundHeldUs = soundHeld,
                soundOutUs = soundOut,
                soundRedRecovered = soundRed,
                wanRepaired = wStats?.get(0) ?: 0L,
                wanNackRepaired = wStats?.get(1) ?: 0L,
                wanReorderSaved = wStats?.get(2) ?: 0L,
                wanMaxDatagram = wStats?.get(3) ?: 0L,
                wanRttP95Us = wStats?.get(4) ?: 0L,
                wanJitterUs = wStats?.get(5) ?: 0L,
                wanFreezeMs = wStats?.get(6) ?: 0L,
                wanEstimatedBps = wStats?.get(7) ?: 0L,
                gamingActive = gamingOn,
                connectionPath = ConnectionPath.fromCode(Core.connectionPath(handle)),
            )
            val age = if (s[5] >= 0) "%.1f ms".format(s[5] / 1000.0) else "–"
            stats = "shown $decoded · dropped ${s[4]} · lost ${s[0]} · keyframes ${s[1]} · round trip %.1f ms · age $age".format(s[2] / 1000.0)
        }
        if (wStats != null && (wStats[4] > 0L || wStats[0] > 0L || wStats[1] > 0L || wStats[2] > 0L || wStats[6] > 0L)) {
            stats += "\n" + "wan: p95 %.1f ms · jitter %.1f ms · fec ${wStats[0]} · nack ${wStats[1]} · ooo ${wStats[2]} · freeze ${wStats[6]} ms · mtu ${wStats[3]} B".format(wStats[4] / 1000.0, wStats[5] / 1000.0)
        }
        if (sSound != null) {
            val out = if (sSound[5] >= 0) "%.0f ms".format(sSound[5] / 1000.0) else "–"
            val redPart = if (soundRed > 0L) " · red $soundRed" else ""
            val line = "sound: buffer %.0f ms · out $out · concealed ${sSound[1]} of ${sSound[0] + sSound[1]} · late ${sSound[2]}$redPart · underruns ${sSound[6]}".format(sSound[4] / 1000.0)
            stats += "\n" + line
            if (++soundTicks % 5 == 0) Log.i(TAG, "$line · depth ${sSound[11]} · peak %.2f · AAudio ${sSound[7]} frames (burst ${sSound[8]}), ${if (sSound[9] == 1L) "exclusive low-latency" else "shared or not low-latency"}".format(sSound[10] / 1000.0))
        }
        main.postDelayed({ tick(gen) }, 1000)
    }

    private inner class Conn(val gen: Int) : Core.Listener {
        private fun post(f: () -> Unit) { main.post { if (gen == generation) f() } }

        override fun onStage(stage: Int) = post {
            val p = phase
            phase = Phase.Connecting(stage, (p as? Phase.Connecting)?.code)
        }

        override fun onPairing(code: String, seconds: Int) = post {
            phase = Phase.Connecting((phase as? Phase.Connecting)?.stage ?: 1, code)
        }

        override fun onStream(description: String, width: Int, height: Int) = post {
            Log.i(TAG, "stream: $description")
            stream = description
            streamSize = width to height
            if (phase !is Phase.Ended) phase = Phase.Streaming
        }

        override fun onSecondFactor(left: Int) = post { phase = Phase.SecondFactor(left) }

        override fun onRumble(pad: Int, large: Int, small: Int) = post {
            gamepads.rumble(pad, large, small)
        }

        override fun onClosed(reason: String) = post {
            Log.i(TAG, "closed: $reason")
            gamepads.release()
            val h = handle
            val code = if (h != 0L) Core.closeCode(h) else -1
            handle = 0L
            applySound()
            applyGamingMode()
            gamepads.session(0L)
            generation++
            if (h != 0L) Thread { Core.close(h) }.start()
            val c = computer
            val name = c?.name ?: "the computer"
            phase = when {
                code == CLOSE_REVOKED -> {
                    c?.let { store.update(it.copy(paired = false)); computer = it.copy(paired = false) }
                    Phase.Ended("$name no longer trusts this $deviceKind", "Turn pairing on at the computer, then pair again.", mustPairAgain = true, byHost = true)
                }
                code >= 0 -> Phase.Ended("$name ended the session", when (code) {
                    CLOSE_DROPPED -> "Someone at the computer ended it."
                    0 -> "The computer stopped sharing its screen, or another device took over."
                    else -> "Something went wrong on the computer. " + plainWords(reason)
                }, byHost = true)
                "isn't the host that was paired" in reason -> Phase.Ended(
                    if (c == null || c.name == c.address) "This isn't the computer this $deviceKind paired with" else "This isn't the $name this $deviceKind paired with",
                    "A different computer, or the same one with a new key, answers at ${c?.address}. If you trust it, forget the old key and pair again.",
                    keyChanged = true,
                )
                else -> Phase.Ended(if (h != 0L) "The connection to $name was lost" else "Can't connect to $name", plainWords(reason), noAnswer = h == 0L && silent(reason))
            }
        }
    }

    /** "phone", "tablet" or "TV", for sentences. */
    var deviceKind = "device"

    companion object {
        const val TAG = "remoteman"
        /** `Client::close_code`: the host revoked this device. */
        const val CLOSE_REVOKED = 3
        /** `Client::close_code`: someone at the host dropped this device. */
        const val CLOSE_DROPPED = 2

        /** Nothing answered at all (it may be asleep), as opposed to an answer that said no. */
        fun silent(reason: String): Boolean = reason.lowercase().let { r ->
            "timed out" in r || "timeout" in r || "unreachable" in r || "no route" in r
        }

        /** The core's reasons are for logs; this says the common ones for people. */
        fun plainWords(reason: String): String {
            val r = reason.lowercase()
            return when {
                "operation not permitted" in r || "eperm" in r ->
                    "remoteman isn't allowed to reach computers on this network. Allow it in Settings, Apps, remoteman, Permissions."
                "look up" in r || "no such host" in r ->
                    "That name wasn't found on this network. Check the address, or use the computer's number (like 192.168.1.20)."
                "timed out" in r || "timeout" in r ->
                    "It didn't answer. Check that it's on, that remoteman is running there, and that this device is on the same network."
                "refused" in r && "the host refused" !in r ->
                    "Nothing answered at that address. Check that remoteman is running on the computer, and the port."
                "isn't paired" in r -> "This device isn't paired with it yet. Turn pairing on at the computer and connect again."
                "the host refused" in r -> reason.substringAfter("the host refused: ").substringAfter(": ").ifEmpty { reason }
                else -> reason.replaceFirstChar { it.uppercase() }
            }
        }
    }
}

/** The model name, which the computer shows for this device. */
val deviceName: String get() = Build.MODEL
