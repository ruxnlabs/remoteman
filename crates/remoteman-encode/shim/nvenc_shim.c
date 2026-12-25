// A small C wrapper over NVENC and the CUDA driver API, so the Rust side needs no bindings to
// NVIDIA's very large structs. Spike quality: one encoder, synchronous, one bitstream buffer.
//
// The headers are FFmpeg's nv-codec-headers (MIT), which load libcuda and libnvidia-encode at
// run time (on Windows, nvEncodeAPI64.dll).
//
// Two ways in for the picture: on Linux, CUDA memory that Vulkan wrote; on Windows, textures
// of a Direct3D 11 device. Everything after the session is opened is the same for both.

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#if !defined(_WIN32)
#include <unistd.h>
#endif

#include "dynlink_loader.h"

#define RM_MAX_INPUTS 8

// Default multiplier for the stream's first keyframe on LAN: nothing waits behind it yet, and at
// one frame's worth it came out starved (38 KiB / 27-32 dB PSNR vs 141 KiB / 34-39 dB at 4x on
// RTX 3080 Ti at 3440x1440 20 Mbit/s). WAN tuning lowers this to 2 to cut initial burst in half;
// mid-stream keyframes keep to key_scale unless scaled per frame.
#define RM_FIRST_KEY_SCALE 4

typedef struct rm_cuda {
    CudaFunctions *cu;
    CUcontext ctx;
    CUexternalMemory mems[RM_MAX_INPUTS];  // what rm_cuda_import took over, to give back
    int n_mems;
} rm_cuda;

typedef struct rm_nvenc_cfg {
    uint32_t codec;       // 0 = HEVC, 1 = AV1
    uint32_t chroma444;   // 0 = 4:2:0, 1 = 4:4:4
    uint32_t width, height, fps, bitrate;
    uint32_t preset;      // 1..7 (P1 fastest)
    uint32_t hdr_pq;      // 0 = BT.709 SDR, 1 = BT.2020 PQ signalling
    uint32_t long_term;   // how many long-term reference frames to keep room for (0: none)
    uint32_t short_term;  // how many recent frames to keep (0: the usual, fitted to the picture)
    // HDR metadata for a BT.2020 PQ stream (hdr_pq): SEI (HEVC) or metadata OBUs (AV1), written on
    // keyframes. hdr_light 0: none. Chromaticities in 0.00002 units (SMPTE ST 2086: green, blue,
    // red, white point; x then y), mastering luminances in 0.0001 cd/m2, MaxCLL and MaxFALL in cd/m2.
    uint32_t hdr_light;
    uint32_t hdr_chroma[8];
    uint32_t hdr_max_lum, hdr_min_lum, hdr_max_cll, hdr_max_fall;
    uint32_t slices;      // HEVC: pictures cut into this many slices (0 or 1: one), so a decoder can use threads
    // The rate buffer is the bitrate divided by this (0: by fps, one frame's worth). The caller
    // gives fewer than fps above 60 Hz: at 240 Hz one frame's worth is a quarter of what it is at
    // 60, and a picture that changes all over (a window opening) comes out coarse however high
    // the rate.
    uint32_t rate_buffer_div;
    // Split encoding (HEVC and AV1): 0 as the driver likes; 1 never; 2, 3 or 4 strips, or as many
    // as the card has encoder engines where it has fewer.
    uint32_t split;
} rm_nvenc_cfg;

// Extended quality and WAN rate-control tuning passed to rm_nvenc_open_v2 /
// rm_nvenc_open_d3d11_v2 / rm_nvenc_set_tuning without changing rm_nvenc_cfg's ABI.
typedef struct rm_nvenc_tuning {
    uint32_t multi_pass;                // 0 = disabled, 1 = quarter-res 2-pass, 2 = full-res 2-pass
    uint32_t spatial_aq;                // 0 = off, 1 = enableAQ = 1
    uint32_t aq_strength;               // 1..15 when spatial_aq != 0 (0 = driver auto)
    uint32_t bitstream_restriction_vui; // HEVC: 1 = set bitstreamRestrictionFlag = 1 in VUI
    uint32_t first_key_scale;           // 0 = default (RM_FIRST_KEY_SCALE), else 1..16 (e.g. 2 WAN, 4 LAN)
    uint32_t vbv_div;                   // for rm_nvenc_set_tuning: 0 = leave unchanged, else VBV divisor
    uint32_t depth;                     // 0 or 10 = 10-bit (default), 8 = 8-bit SDR NV12 (4:2:0 !hdr_pq only)
} rm_nvenc_tuning;

typedef struct rm_nvenc {
    rm_cuda *cuda;
    NvencFunctions *nv;
    NV_ENCODE_API_FUNCTION_LIST f;
    void *enc;
    NV_ENC_INITIALIZE_PARAMS init;
    NV_ENC_CONFIG config;
    NV_ENC_BUFFER_FORMAT fmt;
    int av1;
    uint32_t short_term;  // recent frames kept to refer to
    uint32_t long_term;   // long-term frames: what the encoder agreed to
    uint32_t engines;     // the card's encoder engines for this codec
    uint32_t split;       // the split mode the encoder was opened with (NV_ENC_SPLIT_ENCODE_MODE)
    uint32_t preset_used;     // preset (1..7) actually accepted by the driver
    uint32_t multi_pass_used; // NV_ENC_MULTI_PASS actually accepted by the driver
    uint32_t spatial_aq_used; // active AQ strength (0 when Spatial AQ is off)
    uint32_t depth_used;      // active encoded bit depth (8 or 10)
    uint32_t pitch;
    NV_ENC_REGISTERED_PTR inputs[RM_MAX_INPUTS];
    int n_inputs;
    NV_ENC_OUTPUT_PTR bitstream;
    uint8_t *out;
    size_t out_cap;
    uint32_t last_qp;     // the last frame's average quantiser, as the encoder reported it
    uint32_t vbv_div;     // the rate buffer is the bitrate divided by this
    uint32_t boost_from;  // nonzero while a refining frame is under way
    NV_ENC_RC_PARAMS boost_rc; // the rate control parameters to go back to after it
    MASTERING_DISPLAY_INFO mastering;  // HDR metadata, handed to the encoder with each keyframe
    CONTENT_LIGHT_LEVEL light;
    uint8_t av1_mdcv[25], av1_cll[5];  // the same as AV1 metadata OBU payloads
    NV_ENC_AV1_OBU_PAYLOAD obus[2];
    int hdr_sei;          // whether to hand it over
    int sent_first;       // the first picture, a keyframe whatever is asked, has gone
    uint8_t key_scale;       // lowDelayKeyFrameScale for keyframes after the stream's first
    uint8_t first_key_scale; // lowDelayKeyFrameScale for the stream's first keyframe
    char err[256];
} rm_nvenc;

void rm_nvenc_close(rm_nvenc *e);

#ifndef _WIN32
static int cuda_fail(rm_cuda *c, CUresult r, const char *what, char *err, int errlen) {
    const char *name = NULL;
    if (c && c->cu && c->cu->cuGetErrorName) c->cu->cuGetErrorName(r, &name);
    snprintf(err, errlen, "%s: CUDA error %d (%s)", what, (int)r, name ? name : "?");
    return -1;
}

rm_cuda *rm_cuda_open_pci(const char *pci_bus_id, char *err, int errlen) {
    rm_cuda *c = calloc(1, sizeof *c);
    CUdevice dev;
    CUresult r;
    if (cuda_load_functions(&c->cu, NULL) < 0) { snprintf(err, errlen, "libcuda not found"); free(c); return NULL; }
    if ((r = c->cu->cuInit(0))) {
        cuda_fail(c, r, "CUDA init", err, errlen);
        cuda_free_functions(&c->cu);
        free(c);
        return NULL;
    }
    if (pci_bus_id && pci_bus_id[0]) {
        if (!c->cu->cuDeviceGetByPCIBusId) {
            snprintf(err, errlen, "cuDeviceGetByPCIBusId not available in libcuda");
            cuda_free_functions(&c->cu);
            free(c);
            return NULL;
        }
        r = c->cu->cuDeviceGetByPCIBusId(&dev, pci_bus_id);
    } else {
        r = c->cu->cuDeviceGet(&dev, 0);
    }
    if (r || (r = c->cu->cuCtxCreate(&c->ctx, 0, dev))) {
        cuda_fail(c, r, "CUDA context", err, errlen);
        cuda_free_functions(&c->cu);
        free(c);
        return NULL;
    }
    // Leave the context floating; each call pushes it.
    CUcontext dummy;
    c->cu->cuCtxPopCurrent(&dummy);
    return c;
}

rm_cuda *rm_cuda_open(char *err, int errlen) {
    return rm_cuda_open_pci(NULL, err, errlen);
}

// Import memory exported by Vulkan (an opaque fd; CUDA takes the fd over) and return a device
// pointer to its whole size.
int rm_cuda_import(rm_cuda *c, int fd, uint64_t size, uint64_t *devptr, char *err, int errlen) {
    CUDA_EXTERNAL_MEMORY_HANDLE_DESC h;
    CUDA_EXTERNAL_MEMORY_BUFFER_DESC b;
    CUexternalMemory mem;
    CUdeviceptr ptr;
    CUcontext dummy;
    CUresult r;
    memset(&h, 0, sizeof h);
    memset(&b, 0, sizeof b);
    h.type = CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD;
    h.handle.fd = fd;
    h.size = size;
    b.size = size;
    if (c->n_mems >= RM_MAX_INPUTS) { close(fd); snprintf(err, errlen, "too many inputs"); return -1; }
    if ((r = c->cu->cuCtxPushCurrent(c->ctx))) { close(fd); return cuda_fail(c, r, "push context", err, errlen); }
    r = c->cu->cuImportExternalMemory(&mem, &h);
    if (!r) {
        c->mems[c->n_mems++] = mem;
        r = c->cu->cuExternalMemoryGetMappedBuffer(&ptr, mem, &b);
    } else {
        close(fd);
    }
    c->cu->cuCtxPopCurrent(&dummy);
    if (r) return cuda_fail(c, r, "import Vulkan memory", err, errlen);
    *devptr = (uint64_t)ptr;
    return 0;
}

// Give back the imported memory and the context. Without this every session's context and
// frames stay on the card until the process ends. The encoder using it must be closed first.
void rm_cuda_close(rm_cuda *c) {
    CUcontext dummy;
    int i;
    if (!c) return;
    if (!c->cu->cuCtxPushCurrent(c->ctx)) {
        for (i = 0; i < c->n_mems; i++) c->cu->cuDestroyExternalMemory(c->mems[i]);
        c->cu->cuCtxPopCurrent(&dummy);
    }
    c->cu->cuCtxDestroy(c->ctx);
    cuda_free_functions(&c->cu);
    free(c);
}

#endif

// The CUDA context is made current around each call that touches the inputs; a Direct3D
// session has none.
static void ctx_push(rm_nvenc *e) {
#ifndef _WIN32
    if (e->cuda) e->cuda->cu->cuCtxPushCurrent(e->cuda->ctx);
#else
    (void)e;
#endif
}
static void ctx_pop(rm_nvenc *e) {
#ifndef _WIN32
    CUcontext dummy;
    if (e->cuda) e->cuda->cu->cuCtxPopCurrent(&dummy);
#else
    (void)e;
#endif
}

static int nv_fail(rm_nvenc *e, NVENCSTATUS s, const char *what) {
    const char *detail = e->enc && e->f.nvEncGetLastErrorString ? e->f.nvEncGetLastErrorString(e->enc) : "";
    snprintf(e->err, sizeof e->err, "%s: NVENC status %d %s", what, (int)s, detail ? detail : "");
    return -1;
}

const char *rm_nvenc_error(rm_nvenc *e) { return e->err; }

static int cap(rm_nvenc *e, GUID codec, NV_ENC_CAPS which) {
    NV_ENC_CAPS_PARAM p = { NV_ENC_CAPS_PARAM_VER };
    int v = 0;
    p.capsToQuery = which;
    e->f.nvEncGetEncodeCaps(e->enc, codec, &p, &v);
    return v;
}

// AV1's HDR metadata as OBU payloads of our own: NVENC's AV1 encoder wrote no metadata OBU from
// outputMasteringDisplay/outputMaxCll and the pointers in the picture's parameters (tried on an
// RTX 5090, 2026-11, with the values in HEVC's units and in AV1's). NVENC wraps a payload in an
// OBU of type 5 (metadata) by itself, taking `payloadType` as the metadata_type and adding the
// trailing bits; the payload is the syntax of AV1 spec 6.7.3 (type 1, HDR CLL) and 6.7.4 (type 2,
// HDR MDCV): primaries as 0.16 fixed point (red, green, blue, the order of the spec's index), the
// white point, the maximum luminance as 24.8 and the minimum as 18.14 fixed point. The arrays
// below hold the type byte too (for reading), and the payloads start after it.
static void put16(uint8_t *p, uint32_t v) { p[0] = (uint8_t)(v >> 8); p[1] = (uint8_t)v; }
static void put32(uint8_t *p, uint32_t v) { put16(p, v >> 16); put16(p + 2, v & 0xffff); }

static void av1_metadata(rm_nvenc *e, const rm_nvenc_cfg *cfg) {
    // Our chromaticities come green, blue, red, white (HEVC's order) in units of 0.00002.
    static const int order[4] = { 2, 0, 1, 3 };
    uint8_t *m = e->av1_mdcv, *c = e->av1_cll;
    int i;
    m[0] = 2;
    for (i = 0; i < 4; i++) {
        uint32_t x = (uint32_t)((uint64_t)cfg->hdr_chroma[2 * order[i]] * 65536 / 50000);
        uint32_t y = (uint32_t)((uint64_t)cfg->hdr_chroma[2 * order[i] + 1] * 65536 / 50000);
        put16(m + 1 + 4 * i, x > 65535 ? 65535 : x);
        put16(m + 3 + 4 * i, y > 65535 ? 65535 : y);
    }
    put32(m + 17, (uint32_t)((uint64_t)cfg->hdr_max_lum * 256 / 10000));
    put32(m + 21, (uint32_t)(((uint64_t)cfg->hdr_min_lum * 16384 + 5000) / 10000));
    c[0] = 1;
    put16(c + 1, e->light.maxContentLightLevel);
    put16(c + 3, e->light.maxPicAverageLightLevel);
    e->obus[0].payloadType = 2; e->obus[0].payloadSize = 24; e->obus[0].payload = m + 1;
    e->obus[1].payloadType = 1; e->obus[1].payloadSize = 4; e->obus[1].payload = c + 1;
}

static int is_param_err(NVENCSTATUS s) {
    return s == NV_ENC_ERR_UNSUPPORTED_PARAM || s == NV_ENC_ERR_INVALID_PARAM;
}

// 8-bit SDR fast-path (NV12) is active only when explicitly requested (tuning->depth == 8)
// for 4:2:0 SDR streams; 4:4:4, BT.2020 PQ HDR, and legacy callers (tuning == NULL or depth == 0)
// always stay 10-bit.
static uint32_t effective_depth(const rm_nvenc_cfg *cfg, const rm_nvenc_tuning *tuning) {
    if (tuning && tuning->depth == 8 && !cfg->chroma444 && !cfg->hdr_pq) {
        return 8;
    }
    return 10;
}

static NV_ENC_BUFFER_FORMAT resolve_buffer_format(const rm_nvenc_cfg *cfg, uint32_t depth, int is_directx) {
    if (cfg->chroma444) {
        return is_directx ? NV_ENC_BUFFER_FORMAT_ABGR10 : NV_ENC_BUFFER_FORMAT_YUV444_10BIT;
    }
    return (depth == 8) ? NV_ENC_BUFFER_FORMAT_NV12 : NV_ENC_BUFFER_FORMAT_YUV420_10BIT;
}

static NVENCSTATUS try_init_encoder(
    rm_nvenc *e,
    GUID codec,
    const rm_nvenc_cfg *cfg,
    const rm_nvenc_tuning *tuning,
    uint32_t depth,
    uint32_t preset_num,
    NV_ENC_MULTI_PASS multi_pass,
    int use_aq,
    uint32_t aq_strength,
    NV_ENC_SPLIT_ENCODE_MODE split_mode
) {
    /* Not static: the presets are const variables, not constant expressions, which MSVC's C
       compiler refuses in a static initializer (clang accepts it). */
    const GUID presets[] = {
        NV_ENC_PRESET_P1_GUID, NV_ENC_PRESET_P2_GUID, NV_ENC_PRESET_P3_GUID, NV_ENC_PRESET_P4_GUID,
        NV_ENC_PRESET_P5_GUID, NV_ENC_PRESET_P6_GUID, NV_ENC_PRESET_P7_GUID
    };
    NV_ENC_PRESET_CONFIG preset;
    GUID preset_guid = presets[(preset_num >= 1 && preset_num <= 7 ? preset_num : 1) - 1];
    NV_ENC_BIT_DEPTH bit_depth = (depth == 8) ? NV_ENC_BIT_DEPTH_8 : NV_ENC_BIT_DEPTH_10;
    uint32_t prim = cfg->hdr_pq ? NV_ENC_VUI_COLOR_PRIMARIES_BT2020 : NV_ENC_VUI_COLOR_PRIMARIES_BT709;
    uint32_t trc = cfg->hdr_pq ? NV_ENC_VUI_TRANSFER_CHARACTERISTIC_SMPTE2084 : NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
    uint32_t mat = cfg->hdr_pq ? NV_ENC_VUI_MATRIX_COEFFS_BT2020_NCL : NV_ENC_VUI_MATRIX_COEFFS_BT709;
    NVENCSTATUS s;

    memset(&preset, 0, sizeof preset);
    preset.version = NV_ENC_PRESET_CONFIG_VER;
    preset.presetCfg.version = NV_ENC_CONFIG_VER;
    s = e->f.nvEncGetEncodePresetConfigEx(e->enc, codec, preset_guid, NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY, &preset);
    if (s) return s;

    e->config = preset.presetCfg;
    e->config.version = NV_ENC_CONFIG_VER;
    e->config.gopLength = NVENC_INFINITE_GOPLENGTH;
    e->config.frameIntervalP = 1;
    e->config.rcParams.rateControlMode = NV_ENC_PARAMS_RC_CBR;
    e->config.rcParams.averageBitRate = cfg->bitrate;
    e->config.rcParams.maxBitRate = cfg->bitrate;
    // A rate buffer of one frame keeps frame sizes even, so nothing queues behind a big one; with
    // a divisor below fps it holds a few frames' worth, so a picture that changes all over may
    // take a few frame times instead of coming out coarse.
    e->vbv_div = cfg->rate_buffer_div ? cfg->rate_buffer_div : (cfg->fps ? cfg->fps : 60);
    e->config.rcParams.vbvBufferSize = cfg->bitrate / e->vbv_div;
    e->config.rcParams.vbvInitialDelay = e->config.rcParams.vbvBufferSize;
    e->config.rcParams.enableLookahead = 0;
    e->config.rcParams.zeroReorderDelay = 1;
    if (tuning) {
        e->config.rcParams.multiPass = multi_pass;
        e->config.rcParams.enableAQ = use_aq ? 1 : 0;
        e->config.rcParams.aqStrength = use_aq ? (aq_strength > 15 ? 15 : aq_strength) : 0;
        e->config.rcParams.enableTemporalAQ = 0;
    }
    // What a keyframe keeps to in the stream: ultra-low-latency's own, one frame's worth (1). The
    // stream's first keyframe is given more for itself alone (e->first_key_scale).
    e->key_scale = e->config.rcParams.lowDelayKeyFrameScale;

    if (cfg->codec == 1) {
        NV_ENC_CONFIG_AV1 *a = &e->config.encodeCodecConfig.av1Config;
        e->config.profileGUID = NV_ENC_AV1_PROFILE_MAIN_GUID;
        a->chromaFormatIDC = 1;
        a->inputBitDepth = a->outputBitDepth = bit_depth;
        a->idrPeriod = NVENC_INFINITE_GOPLENGTH;
        a->repeatSeqHdr = 1;
        // The encoder refers back four frames at most whatever this says; the rest is room for
        // the long-term ones.
        a->maxNumRefFramesInDPB = e->short_term + e->long_term;
        a->enableLTR = e->long_term > 0;
        a->ltrNumFrames = e->long_term;
        a->colorPrimaries = prim; a->transferCharacteristics = trc; a->matrixCoefficients = mat;
        a->colorRange = 0;
    } else {
        NV_ENC_CONFIG_HEVC *h = &e->config.encodeCodecConfig.hevcConfig;
        e->config.profileGUID = cfg->chroma444
            ? NV_ENC_HEVC_PROFILE_FREXT_GUID
            : (depth == 8 ? NV_ENC_HEVC_PROFILE_MAIN_GUID : NV_ENC_HEVC_PROFILE_MAIN10_GUID);
        h->chromaFormatIDC = cfg->chroma444 ? 3 : 1;
        h->inputBitDepth = h->outputBitDepth = bit_depth;
        h->idrPeriod = NVENC_INFINITE_GOPLENGTH;
        h->repeatSPSPPS = 1;
        h->maxNumRefFramesInDPB = e->short_term + e->long_term;
        h->enableLTR = e->long_term > 0;
        h->ltrTrustMode = 0;
        h->ltrNumFrames = e->long_term;
        h->hevcVUIParameters.videoSignalTypePresentFlag = 1;
        h->hevcVUIParameters.videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
        h->hevcVUIParameters.videoFullRangeFlag = 0;
        h->hevcVUIParameters.colourDescriptionPresentFlag = 1;
        h->hevcVUIParameters.colourPrimaries = prim;
        h->hevcVUIParameters.transferCharacteristics = trc;
        h->hevcVUIParameters.colourMatrix = mat;
        if (tuning && tuning->bitstream_restriction_vui) {
            // NV_ENC_CONFIG_HEVC_VUI_PARAMETERS exposes bitstreamRestrictionFlag; NVENC emits the
            // HEVC Annex E bitstream restriction parameters (including zero-reorder/MV bounds).
            h->hevcVUIParameters.bitstreamRestrictionFlag = 1;
        }
        if (e->hdr_sei) { h->outputMasteringDisplay = 1; h->outputMaxCll = 1; }
        if (cfg->slices > 1) { h->sliceMode = 3; h->sliceModeData = cfg->slices; }
        if (!cfg->chroma444) {
            // The conversion averages each 2x2 block, so chroma sits in the block's centre.
            h->hevcVUIParameters.chromaSampleLocationFlag = 1;
            h->hevcVUIParameters.chromaSampleLocationTop = 1;
            h->hevcVUIParameters.chromaSampleLocationBot = 1;
        }
    }

    memset(&e->init, 0, sizeof e->init);
    e->init.version = NV_ENC_INITIALIZE_PARAMS_VER;
    e->init.encodeGUID = codec;
    e->init.presetGUID = preset_guid;
    e->init.tuningInfo = NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;
    e->init.encodeWidth = e->init.darWidth = e->init.maxEncodeWidth = cfg->width;
    e->init.encodeHeight = e->init.darHeight = e->init.maxEncodeHeight = cfg->height;
    e->init.frameRateNum = cfg->fps;
    e->init.frameRateDen = 1;
    e->init.enablePTD = 1;
    e->init.encodeConfig = &e->config;
    e->init.splitEncodeMode = split_mode;

    s = e->f.nvEncInitializeEncoder(e->enc, &e->init);
    if (!s) {
        e->split = e->init.splitEncodeMode;
        e->preset_used = (preset_num >= 1 && preset_num <= 7) ? preset_num : 1;
        e->multi_pass_used = (uint32_t)e->config.rcParams.multiPass;
        e->spatial_aq_used = e->config.rcParams.enableAQ
            ? (e->config.rcParams.aqStrength ? e->config.rcParams.aqStrength : 1u)
            : 0u;
        e->depth_used = depth;
    }
    return s;
}

static rm_nvenc *nvenc_open(rm_cuda *cuda, NV_ENC_DEVICE_TYPE device_type, void *device, const rm_nvenc_cfg *cfg, const rm_nvenc_tuning *tuning, char *err, int errlen) {
    rm_nvenc *e = calloc(1, sizeof *e);
    NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS open = { NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER };
    NV_ENC_CREATE_BITSTREAM_BUFFER bs = { NV_ENC_CREATE_BITSTREAM_BUFFER_VER };
    GUID codec = cfg->codec == 1 ? NV_ENC_CODEC_AV1_GUID : NV_ENC_CODEC_HEVC_GUID;
    NV_ENC_SPLIT_ENCODE_MODE req_split = NV_ENC_SPLIT_AUTO_MODE;
    uint32_t depth = effective_depth(cfg, tuning);
    uint32_t req_preset = (cfg->preset >= 1 && cfg->preset <= 7) ? cfg->preset : 1;
    NV_ENC_MULTI_PASS req_mp = NV_ENC_MULTI_PASS_DISABLED;
    int req_aq = 0;
    uint32_t req_aq_str = 0;
    int split_passes;
    int sp;
    NVENCSTATUS s = NV_ENC_ERR_GENERIC;
    if (!e) { snprintf(err, errlen, "out of memory"); return NULL; }
    e->cuda = cuda;
#define FAIL(what) do { nv_fail(e, s, what); snprintf(err, errlen, "%s", e->err); goto fail; } while (0)
    if (nvenc_load_functions(&e->nv, NULL) < 0) { snprintf(err, errlen, "NVIDIA's encoder library (libnvidia-encode, or nvEncodeAPI64.dll) not found"); free(e); return NULL; }
    e->f.version = NV_ENCODE_API_FUNCTION_LIST_VER;
    if ((s = e->nv->NvEncodeAPICreateInstance(&e->f))) FAIL("create API instance");
    open.deviceType = device_type;
    open.device = device;
    open.apiVersion = NVENCAPI_VERSION;
    if ((s = e->f.nvEncOpenEncodeSessionEx(&open, &e->enc))) FAIL("open session");

    if (depth == 10 && !cap(e, codec, NV_ENC_CAPS_SUPPORT_10BIT_ENCODE)) { snprintf(err, errlen, "no 10-bit encode for this codec"); goto fail; }
    // Direct3D has no planar 10-bit 4:4:4 format, and NVENC refuses an R16 texture with the
    // planes stacked (UNORM or UINT: NV_ENC_ERR_UNSUPPORTED_PARAM on registering, 2026-11-19).
    // So from Direct3D 4:4:4 is 10-bit RGB that NVENC converts itself (see below).
    if (cfg->chroma444 && !cap(e, codec, NV_ENC_CAPS_SUPPORT_YUV444_ENCODE)) { snprintf(err, errlen, "no 4:4:4 encode for this codec"); goto fail; }
    if (cfg->codec == 1 && cfg->chroma444) { snprintf(err, errlen, "AV1 4:4:4 isn't supported by NVENC"); goto fail; }

    e->av1 = cfg->codec == 1;
    e->first_key_scale = (tuning && tuning->first_key_scale >= 1 && tuning->first_key_scale <= 16)
        ? (uint8_t)tuning->first_key_scale
        : RM_FIRST_KEY_SCALE;
    if (cfg->hdr_pq && cfg->hdr_light) {
        CHROMA_POINTS *pts[4] = { &e->mastering.g, &e->mastering.b, &e->mastering.r, &e->mastering.whitePoint };
        int i;
        for (i = 0; i < 4; i++) { pts[i]->x = (uint16_t)cfg->hdr_chroma[2 * i]; pts[i]->y = (uint16_t)cfg->hdr_chroma[2 * i + 1]; }
        e->mastering.maxLuma = cfg->hdr_max_lum;
        e->mastering.minLuma = cfg->hdr_min_lum;
        e->light.maxContentLightLevel = (uint16_t)(cfg->hdr_max_cll > 65535 ? 65535 : cfg->hdr_max_cll);
        e->light.maxPicAverageLightLevel = (uint16_t)(cfg->hdr_max_fall > 65535 ? 65535 : cfg->hdr_max_fall);
        e->hdr_sei = 1;
        if (cfg->codec == 1) av1_metadata(e, cfg);
    }
    // How many recent frames the encoder keeps to refer to, and so to fall back on when a newer
    // one is invalidated. Four: AV1 in NVENC has no more.
    e->short_term = 4;
    e->long_term = cfg->long_term;
    // HEVC allows fewer frames in all the larger the picture: at level 5.x, six for pictures
    // over 6,684,672 pixels (an iPad's 3200x2400), and NVENC answers one more by moving the
    // stream to level 6, which not every decoder takes. So there, three recent frames. (Tried
    // on an iPad: four recent and one long-term costs keyframes, because a tenth of its loss
    // reports come too late for the recent frames and one long-term frame is often too new;
    // three and two never does, and is no worse than four and two at level 6.)
    if (!e->av1 && e->long_term > 1 && (uint64_t)cfg->width * cfg->height > 6684672 && (uint64_t)cfg->width * cfg->height <= 8912896) e->short_term = 3;
    // Said outright (for trying layouts out): as said, whatever level that makes.
    if (cfg->short_term) { e->short_term = cfg->short_term; e->long_term = cfg->long_term; }
    if (e->long_term > (uint32_t)cap(e, codec, NV_ENC_CAPS_NUM_MAX_LTR_FRAMES)) e->long_term = cap(e, codec, NV_ENC_CAPS_NUM_MAX_LTR_FRAMES);

    // Split encoding: the picture cut into strips, each encoded by one of the card's encoder
    // engines at the same time. Left to itself the driver does it for large pictures only and
    // with two engines (measured 2026-12-16 on an RTX 5090, which has three: nothing below 4K,
    // two strips at 4K). Clamp forced strip counts to the reported engine count when known so
    // 1-engine cards avoid a failed init round-trip and 2-engine cards get 2-strip split rather
    // than falling back to AUTO (which disables split below 4K).
    e->engines = (uint32_t)cap(e, codec, NV_ENC_CAPS_NUM_ENCODER_ENGINES);
    if (cfg->split == 1) req_split = NV_ENC_SPLIT_DISABLE_MODE;
    else if (cfg->split >= 2 && cfg->split <= 4) {
        if (e->engines == 1) req_split = NV_ENC_SPLIT_AUTO_MODE;
        else if (e->engines >= 2 && cfg->split > e->engines) req_split = (NV_ENC_SPLIT_ENCODE_MODE)e->engines;
        else req_split = (NV_ENC_SPLIT_ENCODE_MODE)cfg->split;
    }

    if (tuning) {
        if (tuning->multi_pass == 1) req_mp = NV_ENC_TWO_PASS_QUARTER_RESOLUTION;
        else if (tuning->multi_pass == 2) req_mp = NV_ENC_TWO_PASS_FULL_RESOLUTION;
        req_aq = tuning->spatial_aq != 0;
        req_aq_str = tuning->aq_strength > 15 ? 15 : tuning->aq_strength;
    }

    split_passes = (req_split != NV_ENC_SPLIT_AUTO_MODE) ? 2 : 1;
    for (sp = 0; sp < split_passes; sp++) {
        NV_ENC_SPLIT_ENCODE_MODE try_split = (sp == 0) ? req_split : NV_ENC_SPLIT_AUTO_MODE;
        s = try_init_encoder(e, codec, cfg, tuning, depth, req_preset, req_mp, req_aq, req_aq_str, try_split);
        if (!s) break;
        // Graceful fallback if the GPU/driver rejects 2-pass, Spatial AQ, or a higher preset.
        if (tuning && is_param_err(s)) {
            if (req_mp != NV_ENC_MULTI_PASS_DISABLED && req_aq) {
                s = try_init_encoder(e, codec, cfg, tuning, depth, req_preset, NV_ENC_MULTI_PASS_DISABLED, req_aq, req_aq_str, try_split);
                if (!s) break;
            }
            if (is_param_err(s) && req_aq) {
                s = try_init_encoder(e, codec, cfg, tuning, depth, req_preset, req_mp, 0, 0, try_split);
                if (!s) break;
            }
            if (is_param_err(s) && req_mp != NV_ENC_MULTI_PASS_DISABLED) {
                s = try_init_encoder(e, codec, cfg, tuning, depth, req_preset, NV_ENC_MULTI_PASS_DISABLED, 0, 0, try_split);
                if (!s) break;
            }
            if (is_param_err(s) && req_preset != 1) {
                s = try_init_encoder(e, codec, cfg, tuning, depth, 1, NV_ENC_MULTI_PASS_DISABLED, 0, 0, try_split);
                if (!s) break;
            }
        }
    }
    if (s) FAIL("initialize encoder");

    // 4:2:0 uses NV12 for 8-bit SDR and YUV420_10BIT (P010) for 10-bit SDR/HDR.
    // 4:4:4 from Direct3D: an R10G10B10A2 texture of R'G'B' (DXGI's R in the low bits is
    // NVENC's ABGR10), converted by NVENC. Its conversion was measured to be BT.709's matrix in
    // limited range (the same mean Y, Cb, Cr as this host's own 4:2:0 conversion of one frame,
    // to half a code value); and with the VUI saying BT.2020 NCL (hdr_pq) it converts with
    // BT.2020's (measured 2026-11-19 on colour bars: Y, Cb, Cr of red, green, blue and white exact
    // to the code value), so 4:4:4 HDR is the same RGB of PQ with BT.2020 primaries.
    e->fmt = resolve_buffer_format(cfg, depth, device_type == NV_ENC_DEVICE_TYPE_DIRECTX);
    if ((s = e->f.nvEncCreateBitstreamBuffer(e->enc, &bs))) FAIL("bitstream buffer");
    e->bitstream = bs.bitstreamBuffer;
    if (tuning) {
        const char *mp_name = e->multi_pass_used == NV_ENC_TWO_PASS_FULL_RESOLUTION ? "2pass-full"
                            : e->multi_pass_used == NV_ENC_TWO_PASS_QUARTER_RESOLUTION ? "2pass-qres"
                            : "1pass";
        snprintf(err, errlen, "ref invalidation %s, %u long-term frames, %u-bit P%u %s aq=%u key=%ux split=%u/%u",
                 cap(e, codec, NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION) ? "supported" : "NOT supported",
                 e->long_term, e->depth_used, e->preset_used, mp_name, e->spatial_aq_used, (unsigned)e->first_key_scale,
                 e->split == NV_ENC_SPLIT_DISABLE_MODE ? 1u : (unsigned)e->split, (unsigned)e->engines);
    } else {
        snprintf(err, errlen, "ref invalidation %s, %u long-term frames",
                 cap(e, codec, NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION) ? "supported" : "NOT supported",
                 e->long_term);
    }
    return e;
fail:
    rm_nvenc_close(e);
    return NULL;
#undef FAIL
}

#ifndef _WIN32
rm_nvenc *rm_nvenc_open(rm_cuda *cuda, const rm_nvenc_cfg *cfg, char *err, int errlen) {
    return nvenc_open(cuda, NV_ENC_DEVICE_TYPE_CUDA, cuda->ctx, cfg, NULL, err, errlen);
}

rm_nvenc *rm_nvenc_open_v2(rm_cuda *cuda, const rm_nvenc_cfg *cfg, const rm_nvenc_tuning *tuning, char *err, int errlen) {
    return nvenc_open(cuda, NV_ENC_DEVICE_TYPE_CUDA, cuda->ctx, cfg, tuning, err, errlen);
}
#else
// `device` is an ID3D11Device*. The encoder works on that device from its own threads, so the
// caller must have switched on the device's multithread protection.
rm_nvenc *rm_nvenc_open_d3d11(void *device, const rm_nvenc_cfg *cfg, char *err, int errlen) {
    return nvenc_open(NULL, NV_ENC_DEVICE_TYPE_DIRECTX, device, cfg, NULL, err, errlen);
}

rm_nvenc *rm_nvenc_open_d3d11_v2(void *device, const rm_nvenc_cfg *cfg, const rm_nvenc_tuning *tuning, char *err, int errlen) {
    return nvenc_open(NULL, NV_ENC_DEVICE_TYPE_DIRECTX, device, cfg, tuning, err, errlen);
}

// Register one ID3D11Texture2D* of the encoder's size as an encoder input: NV12 (8-bit) or
// P010 (10-bit) for 4:2:0, and R10G10B10A2 (R'G'B') for 4:4:4.
int rm_nvenc_register_d3d11(rm_nvenc *e, void *texture) {
    NV_ENC_REGISTER_RESOURCE r = { NV_ENC_REGISTER_RESOURCE_VER };
    NVENCSTATUS s;
    if (e->n_inputs >= RM_MAX_INPUTS) { snprintf(e->err, sizeof e->err, "register input: too many inputs"); return -1; }
    r.resourceType = NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
    r.resourceToRegister = texture;
    r.width = e->init.encodeWidth;
    r.height = e->init.encodeHeight;
    r.pitch = 0;
    r.bufferFormat = e->fmt;
    r.bufferUsage = NV_ENC_INPUT_IMAGE;
    if ((s = e->f.nvEncRegisterResource(e->enc, &r))) return nv_fail(e, s, "register input");
    e->pitch = 0;
    e->inputs[e->n_inputs] = r.registeredResource;
    return e->n_inputs++;
}
#endif

#ifndef _WIN32
// Register one CUDA buffer (planes stacked, `pitch` bytes a row) as an encoder input.
int rm_nvenc_register(rm_nvenc *e, uint64_t devptr, uint32_t pitch) {
    NV_ENC_REGISTER_RESOURCE r = { NV_ENC_REGISTER_RESOURCE_VER };
    NVENCSTATUS s;
    CUcontext dummy;
    if (e->n_inputs >= RM_MAX_INPUTS) return -1;
    r.resourceType = NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR;
    r.resourceToRegister = (void *)(uintptr_t)devptr;
    r.width = e->init.encodeWidth;
    r.height = e->init.encodeHeight;
    r.pitch = pitch;
    r.bufferFormat = e->fmt;
    r.bufferUsage = NV_ENC_INPUT_IMAGE;
    e->cuda->cu->cuCtxPushCurrent(e->cuda->ctx);
    s = e->f.nvEncRegisterResource(e->enc, &r);
    e->cuda->cu->cuCtxPopCurrent(&dummy);
    if (s) return nv_fail(e, s, "register input");
    e->pitch = pitch;
    e->inputs[e->n_inputs] = r.registeredResource;
    return e->n_inputs++;
}
#endif

uint32_t rm_nvenc_last_qp(rm_nvenc *e) { return e->last_qp; }
uint32_t rm_nvenc_short_term(rm_nvenc *e) { return e->short_term; }
uint32_t rm_nvenc_long_term(rm_nvenc *e) { return e->long_term; }
uint32_t rm_nvenc_engines(rm_nvenc *e) { return e->engines; }
uint32_t rm_nvenc_split(rm_nvenc *e) { return e->split == NV_ENC_SPLIT_DISABLE_MODE ? 1 : e->split; }
uint32_t rm_nvenc_preset(rm_nvenc *e) { return e->preset_used; }
uint32_t rm_nvenc_multi_pass(rm_nvenc *e) { return e->multi_pass_used; }
uint32_t rm_nvenc_spatial_aq(rm_nvenc *e) { return e->spatial_aq_used; }
uint32_t rm_nvenc_first_key_scale(rm_nvenc *e) { return e->first_key_scale; }
uint32_t rm_nvenc_depth(rm_nvenc *e) { return e->depth_used; }
uint32_t rm_nvenc_cfg_size(void) { return (uint32_t)sizeof(rm_nvenc_cfg); }
uint32_t rm_nvenc_tuning_size(void) { return (uint32_t)sizeof(rm_nvenc_tuning); }
uint32_t rm_nvenc_resolve_depth(const rm_nvenc_cfg *cfg, const rm_nvenc_tuning *tuning) {
    return cfg ? effective_depth(cfg, tuning) : 10u;
}
uint32_t rm_nvenc_resolve_format(const rm_nvenc_cfg *cfg, const rm_nvenc_tuning *tuning, int is_directx) {
    if (!cfg) return (uint32_t)NV_ENC_BUFFER_FORMAT_UNDEFINED;
    return (uint32_t)resolve_buffer_format(cfg, effective_depth(cfg, tuning), is_directx);
}

static int reconfigure_now(rm_nvenc *e);

static float sanitize_vbv_scale(float s) {
    // Reject NaN, non-positive values, and +Inf without pulling in <math.h>.
    if (!(s > 0.0f) || !(s < 1e9f)) return 0.0f;
    if (s < 0.25f) return 0.25f;
    if (s > 8.0f) return 8.0f;
    return s;
}

static int near_int_scale(float s, uint8_t *out) {
    uint32_t rounded;
    float diff;
    if (s < 1.95f || s > 16.05f) return 0;
    rounded = (uint32_t)(s + 0.5f);
    diff = s - (float)rounded;
    if (diff < 0.0f) diff = -diff;
    if (diff <= 0.05f && rounded >= 2 && rounded <= 16) {
        *out = (uint8_t)rounded;
        return 1;
    }
    return 0;
}

static uint32_t scale_u32(uint32_t v, float scale) {
    double scaled = (double)v * (double)scale + 0.5;
    if (scaled >= (double)0xffffffffu) return 0xffffffffu;
    if (scaled < 1.0) return v ? 1u : 0u;
    return (uint32_t)scaled;
}

// Update live-adjustable tuning (first_key_scale, VBV divisor, Spatial AQ) on an open session.
int rm_nvenc_set_tuning(rm_nvenc *e, const rm_nvenc_tuning *tuning) {
    int need_reconfig = 0;
    NV_ENC_RC_PARAMS saved_rc;
    uint32_t saved_vbv_div;
    uint32_t want_aq;
    uint32_t want_str;
    if (!e || !tuning) return -1;
    if (tuning->first_key_scale >= 1 && tuning->first_key_scale <= 16) {
        e->first_key_scale = (uint8_t)tuning->first_key_scale;
    } else if (tuning->first_key_scale == 0) {
        e->first_key_scale = RM_FIRST_KEY_SCALE;
    }
    if (e->boost_from) return 0;
    saved_rc = e->config.rcParams;
    saved_vbv_div = e->vbv_div;
    if (tuning->vbv_div > 0 && tuning->vbv_div != e->vbv_div) {
        e->vbv_div = tuning->vbv_div;
        e->config.rcParams.vbvBufferSize = e->config.rcParams.averageBitRate / e->vbv_div;
        e->config.rcParams.vbvInitialDelay = e->config.rcParams.vbvBufferSize;
        need_reconfig = 1;
    }
    want_aq = tuning->spatial_aq ? 1u : 0u;
    want_str = want_aq ? (tuning->aq_strength > 15 ? 15u : tuning->aq_strength) : 0u;
    if (e->config.rcParams.enableAQ != want_aq || e->config.rcParams.aqStrength != want_str) {
        e->config.rcParams.enableAQ = want_aq;
        e->config.rcParams.aqStrength = want_str;
        need_reconfig = 1;
    }
    if (!need_reconfig) return 0;
    if (reconfigure_now(e)) {
        // Live AQ toggle may be refused by some drivers; retry VBV-only update if VBV changed.
        e->config.rcParams = saved_rc;
        if (tuning->vbv_div > 0 && tuning->vbv_div != saved_vbv_div) {
            e->vbv_div = tuning->vbv_div;
            e->config.rcParams.vbvBufferSize = e->config.rcParams.averageBitRate / e->vbv_div;
            e->config.rcParams.vbvInitialDelay = e->config.rcParams.vbvBufferSize;
            if (!reconfigure_now(e)) return 0;
        }
        e->config.rcParams = saved_rc;
        e->vbv_div = saved_vbv_div;
        return -1;
    }
    e->spatial_aq_used = e->config.rcParams.enableAQ
        ? (e->config.rcParams.aqStrength ? e->config.rcParams.aqStrength : 1u)
        : 0u;
    return 0;
}

// Encode input `idx` with an optional per-frame VBV scale (`vbv_scale`).
// `vbv_scale <= 0`: default policy (e->first_key_scale for the stream's first keyframe, 1.0x
// otherwise). For `first` IDR, integer scales >= 2 (e.g. 2.0 WAN, 4.0 LAN) use NVENC's
// lowDelayKeyFrameScale; non-unit scales on P-frames (e.g. 1.75x LTR recovery) or mid-stream IDRs
// (e.g. 1.25x WAN IDR) temporarily scale CBR bitrate & VBV for that single frame without reset.
int rm_nvenc_encode_scaled(rm_nvenc *e, int idx, uint64_t timestamp, int force_idr, int first, int mark, uint32_t use, float vbv_scale, const uint8_t **data, uint32_t *size, int *key, uint32_t *long_term) {
    NV_ENC_MAP_INPUT_RESOURCE map = { NV_ENC_MAP_INPUT_RESOURCE_VER };
    NV_ENC_PIC_PARAMS pic = { NV_ENC_PIC_PARAMS_VER };
    NV_ENC_LOCK_BITSTREAM lock = { NV_ENC_LOCK_BITSTREAM_VER };
    NV_ENC_RC_PARAMS saved_rc;
    NVENCSTATUS s;
    int rc = -1;
    int is_first_key = first && (force_idr || !e->sent_first);
    int room_key = 0;
    int room_rc = 0;
    float scale = sanitize_vbv_scale(vbv_scale);
    memset(&saved_rc, 0, sizeof saved_rc);
    if (idx < 0 || idx >= e->n_inputs) { snprintf(e->err, sizeof e->err, "encode: no input %d", idx); return -1; }
    // Per-frame budget adjustment: raised before this picture and put back immediately after, with
    // no keyframe and no rate-control reset. Skipped while a refining boost owns RC params.
    if (!e->boost_from) {
        if (is_first_key) {
            uint8_t target_key_scale = 0;
            if (scale == 0.0f) {
                target_key_scale = e->first_key_scale ? e->first_key_scale : RM_FIRST_KEY_SCALE;
            } else {
                near_int_scale(scale, &target_key_scale);
            }
            if (target_key_scale > 0 && target_key_scale != e->key_scale) {
                e->config.rcParams.lowDelayKeyFrameScale = target_key_scale;
                if (!reconfigure_now(e)) {
                    room_key = 1;
                } else {
                    e->config.rcParams.lowDelayKeyFrameScale = e->key_scale;
                }
            } else if (target_key_scale == 0 && scale > 0.0f) {
                float delta = scale - 1.0f;
                if (delta < 0.0f) delta = -delta;
                if (delta > 0.01f) {
                    saved_rc = e->config.rcParams;
                    e->config.rcParams.averageBitRate = scale_u32(saved_rc.averageBitRate, scale);
                    e->config.rcParams.maxBitRate = scale_u32(saved_rc.maxBitRate, scale);
                    e->config.rcParams.vbvBufferSize = scale_u32(saved_rc.vbvBufferSize, scale);
                    e->config.rcParams.vbvInitialDelay = scale_u32(saved_rc.vbvInitialDelay, scale);
                    if (!reconfigure_now(e)) {
                        room_rc = 1;
                    } else {
                        e->config.rcParams = saved_rc;
                    }
                }
            }
        } else if (scale > 0.0f) {
            float delta = scale - 1.0f;
            if (delta < 0.0f) delta = -delta;
            if (delta > 0.01f) {
                saved_rc = e->config.rcParams;
                e->config.rcParams.averageBitRate = scale_u32(saved_rc.averageBitRate, scale);
                e->config.rcParams.maxBitRate = scale_u32(saved_rc.maxBitRate, scale);
                e->config.rcParams.vbvBufferSize = scale_u32(saved_rc.vbvBufferSize, scale);
                e->config.rcParams.vbvInitialDelay = scale_u32(saved_rc.vbvInitialDelay, scale);
                if (!reconfigure_now(e)) {
                    room_rc = 1;
                } else {
                    e->config.rcParams = saved_rc;
                }
            }
        }
    }
    ctx_push(e);
    map.registeredResource = e->inputs[idx];
    if ((s = e->f.nvEncMapInputResource(e->enc, &map))) { nv_fail(e, s, "map input"); goto out; }
    pic.inputBuffer = map.mappedResource;
    pic.bufferFmt = map.mappedBufferFmt;
    pic.inputWidth = e->init.encodeWidth;
    pic.inputHeight = e->init.encodeHeight;
    pic.inputPitch = e->pitch;
    pic.outputBitstream = e->bitstream;
    pic.pictureStruct = NV_ENC_PIC_STRUCT_FRAME;
    pic.inputTimeStamp = timestamp;
    pic.encodePicFlags = force_idr ? NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS : 0;
    // The HDR metadata goes with every keyframe: the first picture, and those asked for.
    if (e->hdr_sei && (force_idr || !e->sent_first)) {
        if (e->av1) {
            pic.codecPicParams.av1PicParams.obuPayloadArray = e->obus;
            pic.codecPicParams.av1PicParams.obuPayloadArrayCnt = 2;
        } else {
            pic.codecPicParams.hevcPicParams.pMasteringDisplay = &e->mastering;
            pic.codecPicParams.hevcPicParams.pMaxCll = &e->light;
        }
    }
    e->sent_first = 1;
    if (e->long_term && e->av1) {
        NV_ENC_PIC_PARAMS_AV1 *p = &pic.codecPicParams.av1PicParams;
        if (mark >= 0) { p->ltrMarkFrame = 1; p->ltrMarkFrameIdx = mark; }
        if (use) { p->ltrUseFrames = 1; p->ltrUseFrameBitmap = use; }
    } else if (e->long_term) {
        NV_ENC_PIC_PARAMS_HEVC *p = &pic.codecPicParams.hevcPicParams;
        if (mark >= 0) { p->ltrMarkFrame = 1; p->ltrMarkFrameIdx = mark; }
        if (use) { p->ltrUseFrames = 1; p->ltrUseFrameBitmap = use; }
    }
    s = e->f.nvEncEncodePicture(e->enc, &pic);
    if (s) { nv_fail(e, s, "encode"); e->f.nvEncUnmapInputResource(e->enc, map.mappedResource); goto out; }
    lock.outputBitstream = e->bitstream;
    if ((s = e->f.nvEncLockBitstream(e->enc, &lock))) { nv_fail(e, s, "lock bitstream"); e->f.nvEncUnmapInputResource(e->enc, map.mappedResource); goto out; }
    if (lock.bitstreamSizeInBytes > e->out_cap) {
        size_t next_cap = (size_t)lock.bitstreamSizeInBytes * 2;
        uint8_t *grown = realloc(e->out, next_cap);
        if (!grown) {
            snprintf(e->err, sizeof e->err, "out of memory for %u-byte bitstream", lock.bitstreamSizeInBytes);
            e->f.nvEncUnlockBitstream(e->enc, e->bitstream);
            e->f.nvEncUnmapInputResource(e->enc, map.mappedResource);
            goto out;
        }
        e->out = grown;
        e->out_cap = next_cap;
    }
    memcpy(e->out, lock.bitstreamBufferPtr, lock.bitstreamSizeInBytes);
    *data = e->out;
    *size = lock.bitstreamSizeInBytes;
    *key = lock.pictureType == NV_ENC_PIC_TYPE_IDR || lock.pictureType == NV_ENC_PIC_TYPE_I;
    e->last_qp = lock.frameAvgQP;
    *long_term = (lock.ltrFrame ? 0x80000000u | (lock.ltrFrameIdx & 0xff) << 16 : 0) | (lock.ltrFrameBitmap & 0xffff);
    e->f.nvEncUnlockBitstream(e->enc, e->bitstream);
    e->f.nvEncUnmapInputResource(e->enc, map.mappedResource);
    rc = 0;
out:
    ctx_pop(e);
    if (room_key) {
        e->config.rcParams.lowDelayKeyFrameScale = e->key_scale;
        if (reconfigure_now(e)) rc = -1;
    } else if (room_rc) {
        e->config.rcParams = saved_rc;
        if (reconfigure_now(e)) rc = -1;
    }
    return rc;
}

// Legacy entrypoint preserved unchanged for existing callers.
int rm_nvenc_encode(rm_nvenc *e, int idx, uint64_t timestamp, int force_idr, int first, int mark, uint32_t use, const uint8_t **data, uint32_t *size, int *key, uint32_t *long_term) {
    return rm_nvenc_encode_scaled(e, idx, timestamp, force_idr, first, mark, use, 0.0f, data, size, key, long_term);
}

// Change the target bitrate on the running encoder, with no keyframe.
int rm_nvenc_set_bitrate(rm_nvenc *e, uint32_t bitrate) {
    NV_ENC_RECONFIGURE_PARAMS r = { NV_ENC_RECONFIGURE_PARAMS_VER };
    NV_ENC_RC_PARAMS saved_rc;
    uint32_t new_vbv = bitrate / (e->vbv_div ? e->vbv_div : 60);
    NVENCSTATUS s;
    if (e->config.rcParams.averageBitRate == bitrate
        && e->config.rcParams.maxBitRate == bitrate
        && e->config.rcParams.vbvBufferSize == new_vbv
        && e->config.rcParams.vbvInitialDelay == new_vbv) {
        return 0;
    }
    saved_rc = e->config.rcParams;
    e->config.rcParams.averageBitRate = bitrate;
    e->config.rcParams.maxBitRate = bitrate;
    e->config.rcParams.vbvBufferSize = new_vbv;
    e->config.rcParams.vbvInitialDelay = new_vbv;
    r.reInitEncodeParams = e->init;
    r.reInitEncodeParams.encodeConfig = &e->config;
    r.resetEncoder = 0;
    r.forceIDR = 0;
    if ((s = e->f.nvEncReconfigureEncoder(e->enc, &r))) {
        e->config.rcParams = saved_rc;
        return nv_fail(e, s, "reconfigure");
    }
    return 0;
}

// Static refinement: the next frame may take `factor` times the usual bits. begin raises the
// rate (and the rate buffer with it, one frame's worth) without a keyframe; end puts back what
// was there. The caller does both around one frame.
static int reconfigure_now(rm_nvenc *e) {
    NV_ENC_RECONFIGURE_PARAMS r = { NV_ENC_RECONFIGURE_PARAMS_VER };
    NVENCSTATUS s;
    r.reInitEncodeParams = e->init;
    r.reInitEncodeParams.encodeConfig = &e->config;
    r.resetEncoder = 0;
    r.forceIDR = 0;
    if ((s = e->f.nvEncReconfigureEncoder(e->enc, &r))) return nv_fail(e, s, "reconfigure");
    return 0;
}

// With qp != 0 the encoder is put in constant-QP mode at that quantiser for the frame; if it
// refuses (or qp is 0) the rate is raised `factor` times instead. end puts back the rate
// control parameters as they were.
int rm_nvenc_boost_begin(rm_nvenc *e, uint32_t factor, uint32_t qp) {
    uint64_t up;
    if (e->boost_from) return 0;
    e->boost_rc = e->config.rcParams;
    e->boost_from = 1;
    if (qp) {
        NV_ENC_RC_PARAMS *rc = &e->config.rcParams;
        rc->rateControlMode = NV_ENC_PARAMS_RC_CONSTQP;
        rc->constQP.qpInterP = qp;
        rc->constQP.qpInterB = qp;
        rc->constQP.qpIntra = qp;
        if (!reconfigure_now(e)) return 0;
        e->config.rcParams = e->boost_rc;
    }
    up = (uint64_t)e->boost_rc.averageBitRate * factor;
    return rm_nvenc_set_bitrate(e, up > 0xffffffffu ? 0xffffffffu : (uint32_t)up);
}

int rm_nvenc_boost_end(rm_nvenc *e) {
    if (!e->boost_from) return 0;
    e->boost_from = 0;
    e->config.rcParams = e->boost_rc;
    return reconfigure_now(e);
}

// Tell the encoder the frame with this timestamp never arrived: later frames must not refer to it.
int rm_nvenc_invalidate(rm_nvenc *e, uint64_t timestamp) {
    NVENCSTATUS s = e->f.nvEncInvalidateRefFrames(e->enc, timestamp);
    if (s) return nv_fail(e, s, "invalidate reference");
    return 0;
}

void rm_nvenc_close(rm_nvenc *e) {
    int i;
    if (!e) return;
    for (i = 0; i < e->n_inputs; i++) e->f.nvEncUnregisterResource(e->enc, e->inputs[i]);
    if (e->bitstream) e->f.nvEncDestroyBitstreamBuffer(e->enc, e->bitstream);
    if (e->enc) e->f.nvEncDestroyEncoder(e->enc);
    nvenc_free_functions(&e->nv);
    free(e->out);
    free(e);
}
