package com.ruxn.remoteman

import android.media.MediaCodecInfo.CodecCapabilities
import android.media.MediaCodecInfo.CodecProfileLevel
import android.media.MediaCodecList
import android.os.Build

/**
 * What this device decodes, for the host to choose from: "av1", "av1-8", "hevc", "hevc-8".
 * 10-bit hardware decoders are preferred, with 8-bit hardware fallback for chips or streams
 * without 10-bit support.
 */
object Decoders {
    val isEmulator: Boolean
        get() = Build.HARDWARE == "ranchu" || Build.FINGERPRINT.contains("generic")

    data class Capability(val label: String, val decoder: String?, val lowLatency: Boolean)

    /**
     * The decoder to use for [mime] in [profile]: never one for protected content only, and one
     * with a low-latency mode if there is one. Qualcomm lists those apart
     * (`c2.qti.av1.decoder.low_latency` beside `c2.qti.av1.decoder`); others have one decoder
     * that does both (Google's on the Pixel).
     */
    fun has(mime: String, profile: Int, hardwareOnly: Boolean): String? =
        findInfo(mime, profile, hardwareOnly)?.first

    private fun findInfo(mime: String, profile: Int, hardwareOnly: Boolean): Pair<String, Boolean>? {
        val fit = MediaCodecList(MediaCodecList.ALL_CODECS).codecInfos.filter { info ->
            if (info.isEncoder || mime !in info.supportedTypes) return@filter false
            if (hardwareOnly && !info.isHardwareAccelerated) return@filter false
            val caps = info.getCapabilitiesForType(mime)
            !caps.isFeatureRequired(CodecCapabilities.FEATURE_SecurePlayback) && caps.profileLevels.any { it.profile == profile }
        }
        val quick = fit.firstOrNull { it.getCapabilitiesForType(mime).isFeatureSupported(CodecCapabilities.FEATURE_LowLatency) }
        val chosen = quick ?: fit.firstOrNull() ?: return null
        return chosen.name to (quick != null)
    }

    /** Pure ordering helper (unit-tested) for [CodecChoice] + available 10-bit/8-bit decoders. */
    fun buildList(
        pref: CodecChoice,
        av1Ten: Boolean,
        av1Eight: Boolean,
        hevcTen: Boolean,
        hevcEight: Boolean,
    ): List<String> {
        val av1 = buildList {
            if (av1Ten) add("av1")
            if (av1Eight) add("av1-8")
        }
        val hevc = buildList {
            if (hevcTen) add("hevc")
            if (hevcEight) add("hevc-8")
        }
        return when (pref) {
            CodecChoice.Auto -> av1 + hevc
            CodecChoice.Hevc -> hevc.ifEmpty { av1 }
            CodecChoice.Av1 -> av1.ifEmpty { hevc }
        }
    }

    /** Tell the Rust core which decoder name to instantiate for each codec and bit depth. */
    fun choose() {
        val hw = !isEmulator
        has("video/av01", CodecProfileLevel.AV1ProfileMain10, hw)?.let {
            Core.useDecoder("video/av01", it)
            Core.useDecoderDepth("video/av01", 10, it)
        }
        has("video/av01", CodecProfileLevel.AV1ProfileMain8, hw)?.let {
            Core.useDecoderDepth("video/av01", 8, it)
        }
        has("video/hevc", CodecProfileLevel.HEVCProfileMain10, hw)?.let {
            Core.useDecoder("video/hevc", it)
            Core.useDecoderDepth("video/hevc", 10, it)
        }
        has("video/hevc", CodecProfileLevel.HEVCProfileMain, hw)?.let {
            Core.useDecoderDepth("video/hevc", 8, it)
        }
    }

    /** In order of preference. The emulator has only software decoders, which do for testing. */
    fun list(pref: CodecChoice = CodecChoice.Auto): String {
        val hw = !isEmulator
        return buildList(
            pref = pref,
            av1Ten = has("video/av01", CodecProfileLevel.AV1ProfileMain10, hw) != null,
            av1Eight = has("video/av01", CodecProfileLevel.AV1ProfileMain8, hw) != null,
            hevcTen = has("video/hevc", CodecProfileLevel.HEVCProfileMain10, hw) != null,
            hevcEight = has("video/hevc", CodecProfileLevel.HEVCProfileMain, hw) != null,
        ).joinToString(",")
    }

    fun capabilities(): List<Capability> {
        val hw = !isEmulator
        val av1Ten = findInfo("video/av01", CodecProfileLevel.AV1ProfileMain10, hw)
        val av1Eight = findInfo("video/av01", CodecProfileLevel.AV1ProfileMain8, hw)
        val hevcTen = findInfo("video/hevc", CodecProfileLevel.HEVCProfileMain10, hw)
        val hevcEight = findInfo("video/hevc", CodecProfileLevel.HEVCProfileMain, hw)
        return listOf(
            Capability("AV1 10-bit", av1Ten?.first, av1Ten?.second == true),
            Capability("AV1 8-bit", av1Eight?.first, av1Eight?.second == true),
            Capability("HEVC 10-bit", hevcTen?.first, hevcTen?.second == true),
            Capability("HEVC 8-bit", hevcEight?.first, hevcEight?.second == true),
        )
    }

    fun describe(): String = capabilities().joinToString("\n") { c ->
        val ll = if (c.lowLatency) " (low-latency)" else ""
        "${c.label}: ${c.decoder ?: "none"}$ll"
    }
}
