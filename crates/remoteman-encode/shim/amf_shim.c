// A small C wrapper over AMD's Advanced Media Framework (AMF) C API for hardware HEVC and AV1
// encoding on Windows from Direct3D 11 textures (NV12 8-bit SDR or P010 10-bit SDR/HDR10).
//
// The headers are AMD's MIT-licensed AMF SDK (vendor/amf/), loaded at run time from amfrt64.dll.
// On non-Windows targets, the configuration/encode/teardown code still compiles so the C API
// usage is type-checked on every platform; rm_amf_open_d3d11 returns NULL with a clear message.

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#endif

#include "core/Factory.h"
#include "core/Platform.h"
#include "core/Result.h"
#include "core/Version.h"
#include "core/Context.h"
#include "core/Surface.h"
#include "core/Buffer.h"
#include "core/PropertyStorage.h"
#include "core/Variant.h"
#include "components/Component.h"
#include "components/ColorSpace.h"
#include "components/VideoEncoderHEVC.h"
#include "components/VideoEncoderAV1.h"

#define RM_AMF_MAX_INPUTS 8
#define RM_AMF_MAX_LTR 4
#define RM_AMF_POLL_MS 1000

typedef struct rm_amf_cfg {
    uint32_t codec;           // 0 = HEVC, 1 = AV1
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    uint32_t bitrate;
    uint32_t depth;           // 8 (NV12) or 10 (P010)
    uint32_t hdr_pq;          // 0 = BT.709 SDR, 1 = BT.2020 PQ
    uint32_t long_term;       // requested LTR slots (0..4)
    uint32_t hdr_light;       // 0 = none, 1 = attach AMFHDRMetadata
    uint32_t hdr_chroma[8];   // G, B, R, W (x, y) in SMPTE ST 2086 0.00002 units
    uint32_t hdr_max_lum;     // 0.0001 cd/m2
    uint32_t hdr_min_lum;     // 0.0001 cd/m2
    uint32_t hdr_max_cll;     // cd/m2
    uint32_t hdr_max_fall;    // cd/m2
    uint32_t rate_buffer_div; // VBV divisor (0 => fps)
    uint32_t gaming;          // 0 = desktop, 1 = interactive gaming
} rm_amf_cfg;

typedef struct rm_amf {
#ifdef _WIN32
    HMODULE dll;
    int owns_dll;
#endif
    AMFFactory *factory;
    AMFContext *context;
    AMFComponent *encoder;
    AMFBuffer *hdr_buf;
    void *inputs[RM_AMF_MAX_INPUTS];
    int n_inputs;
    int av1;
    uint32_t depth_used;
    uint32_t long_term;
    uint32_t bitrate;
    uint32_t vbv_div;
    int sent_first;
    uint8_t *out;
    size_t out_cap;
    char err[256];
} rm_amf;

uint32_t rm_amf_cfg_size(void) {
    return (uint32_t)sizeof(rm_amf_cfg);
}

uint32_t rm_amf_resolve_depth(uint32_t depth, uint32_t hdr_pq) {
    return (depth == 8u && !hdr_pq) ? 8u : 10u;
}

uint32_t rm_amf_calc_vbv_size(uint32_t bitrate, uint32_t fps, uint32_t rate_buffer_div) {
    uint32_t div = rate_buffer_div ? rate_buffer_div : (fps ? fps : 60u);
    uint32_t size = bitrate / div;
    if (size < 65536u) size = 65536u;
    return size;
}

static void amf_set_err(rm_amf *e, const char *what, AMF_RESULT res) {
    snprintf(e->err, sizeof e->err, "AMF %s failed (result %d)", what, (int)res);
}

static void amf_set_int64(AMFComponent *comp, const wchar_t *name, amf_int64 val, AMF_RESULT *out_res) {
    AMFVariantStruct var;
    memset(&var, 0, sizeof var);
    AMFVariantAssignInt64(&var, val);
    AMF_RESULT r = comp->pVtbl->SetProperty(comp, name, var);
    AMFVariantClear(&var);
    if (out_res) *out_res = r;
}

static void amf_set_bool(AMFComponent *comp, const wchar_t *name, amf_bool val, AMF_RESULT *out_res) {
    AMFVariantStruct var;
    memset(&var, 0, sizeof var);
    AMFVariantAssignBool(&var, val);
    AMF_RESULT r = comp->pVtbl->SetProperty(comp, name, var);
    AMFVariantClear(&var);
    if (out_res) *out_res = r;
}

static void amf_set_size(AMFComponent *comp, const wchar_t *name, amf_int32 w, amf_int32 h, AMF_RESULT *out_res) {
    AMFSize sz = AMFConstructSize(w, h);
    AMFVariantStruct var;
    memset(&var, 0, sizeof var);
    AMFVariantAssignSize(&var, &sz);
    AMF_RESULT r = comp->pVtbl->SetProperty(comp, name, var);
    AMFVariantClear(&var);
    if (out_res) *out_res = r;
}

static void amf_set_rate(AMFComponent *comp, const wchar_t *name, amf_uint32 num, amf_uint32 den, AMF_RESULT *out_res) {
    AMFRate rate = AMFConstructRate(num, den);
    AMFVariantStruct var;
    memset(&var, 0, sizeof var);
    AMFVariantAssignRate(&var, &rate);
    AMF_RESULT r = comp->pVtbl->SetProperty(comp, name, var);
    AMFVariantClear(&var);
    if (out_res) *out_res = r;
}

static AMF_RESULT amf_set_buf_prop_comp(AMFComponent *comp, const wchar_t *name, AMFBuffer *buf) {
    AMFInterface *iface = NULL;
    AMFGuid iid = IID_AMFInterface();
    AMF_RESULT r = buf->pVtbl->QueryInterface(buf, &iid, (void **)&iface);
    if (r != AMF_OK || !iface) return r != AMF_OK ? r : AMF_NO_INTERFACE;
    AMFVariantStruct var;
    memset(&var, 0, sizeof var);
    AMFVariantAssignInterface(&var, iface);
    iface->pVtbl->Release(iface);
    r = comp->pVtbl->SetProperty(comp, name, var);
    AMFVariantClear(&var);
    return r;
}

static AMF_RESULT amf_set_buf_prop_surf(AMFSurface *surf, const wchar_t *name, AMFBuffer *buf) {
    AMFInterface *iface = NULL;
    AMFGuid iid = IID_AMFInterface();
    AMF_RESULT r = buf->pVtbl->QueryInterface(buf, &iid, (void **)&iface);
    if (r != AMF_OK || !iface) return r != AMF_OK ? r : AMF_NO_INTERFACE;
    AMFVariantStruct var;
    memset(&var, 0, sizeof var);
    AMFVariantAssignInterface(&var, iface);
    iface->pVtbl->Release(iface);
    r = surf->pVtbl->SetProperty(surf, name, var);
    AMFVariantClear(&var);
    return r;
}

static void amf_surf_set_int64(AMFSurface *surf, const wchar_t *name, amf_int64 val) {
    AMFVariantStruct var;
    memset(&var, 0, sizeof var);
    AMFVariantAssignInt64(&var, val);
    surf->pVtbl->SetProperty(surf, name, var);
    AMFVariantClear(&var);
}

static void amf_surf_set_bool(AMFSurface *surf, const wchar_t *name, amf_bool val) {
    AMFVariantStruct var;
    memset(&var, 0, sizeof var);
    AMFVariantAssignBool(&var, val);
    surf->pVtbl->SetProperty(surf, name, var);
    AMFVariantClear(&var);
}

static int amf_buf_get_int64(AMFBuffer *buf, const wchar_t *name, amf_int64 *out) {
    AMFVariantStruct var;
    memset(&var, 0, sizeof var);
    if (buf->pVtbl->GetProperty(buf, name, &var) != AMF_OK) return 0;
    if (var.type == AMF_VARIANT_INT64) {
        *out = var.int64Value;
        AMFVariantClear(&var);
        return 1;
    }
    AMFVariantClear(&var);
    return 0;
}

static AMFBuffer *amf_alloc_hdr_buffer(AMFContext *ctx, const rm_amf_cfg *cfg) {
    AMFBuffer *buf = NULL;
    if (!cfg->hdr_pq || !cfg->hdr_light) return NULL;
    if (ctx->pVtbl->AllocBuffer(ctx, AMF_MEMORY_HOST, sizeof(AMFHDRMetadata), &buf) != AMF_OK || !buf) {
        return NULL;
    }
    AMFHDRMetadata *m = (AMFHDRMetadata *)buf->pVtbl->GetNative(buf);
    if (!m) {
        buf->pVtbl->Release(buf);
        return NULL;
    }
    memset(m, 0, sizeof *m);
    // hdr_chroma order: G, B, R, W (x then y), matching HdrLight::BT2020 in lib.rs.
    m->greenPrimary[0] = (amf_uint16)cfg->hdr_chroma[0];
    m->greenPrimary[1] = (amf_uint16)cfg->hdr_chroma[1];
    m->bluePrimary[0]  = (amf_uint16)cfg->hdr_chroma[2];
    m->bluePrimary[1]  = (amf_uint16)cfg->hdr_chroma[3];
    m->redPrimary[0]   = (amf_uint16)cfg->hdr_chroma[4];
    m->redPrimary[1]   = (amf_uint16)cfg->hdr_chroma[5];
    m->whitePoint[0]   = (amf_uint16)cfg->hdr_chroma[6];
    m->whitePoint[1]   = (amf_uint16)cfg->hdr_chroma[7];
    m->maxMasteringLuminance = cfg->hdr_max_lum;
    m->minMasteringLuminance = cfg->hdr_min_lum;
    m->maxContentLightLevel = (amf_uint16)(cfg->hdr_max_cll > 65535u ? 65535u : cfg->hdr_max_cll);
    m->maxFrameAverageLightLevel = (amf_uint16)(cfg->hdr_max_fall > 65535u ? 65535u : cfg->hdr_max_fall);
    return buf;
}

static uint32_t amf_query_max_ltr(AMFComponent *enc, int av1) {
    AMFCaps *caps = NULL;
    if (enc->pVtbl->GetCaps(enc, &caps) != AMF_OK || !caps) return RM_AMF_MAX_LTR;
    uint32_t max_ltr = RM_AMF_MAX_LTR;
    if (av1) {
        AMFVariantStruct var;
        memset(&var, 0, sizeof var);
        if (caps->pVtbl->GetProperty(caps, AMF_VIDEO_ENCODER_AV1_CAP_MAX_NUM_LTR_FRAMES, &var) == AMF_OK && var.type == AMF_VARIANT_INT64) {
            if (var.int64Value <= 0) max_ltr = 0;
            else if (var.int64Value < (amf_int64)max_ltr) max_ltr = (uint32_t)var.int64Value;
        }
        AMFVariantClear(&var);
    }
    caps->pVtbl->Release(caps);
    return max_ltr;
}

static AMF_RESULT amf_configure_hevc(AMFComponent *enc, const rm_amf_cfg *cfg, uint32_t depth, uint32_t vbv_size, uint32_t ltr_count, AMFBuffer *hdr_buf) {
    AMF_RESULT r = AMF_OK;
    uint64_t pixels = (uint64_t)cfg->width * (uint64_t)cfg->height;
    int speed = cfg->gaming || pixels >= 8000000ull || cfg->fps > 90u;
    amf_int64 color_profile = cfg->hdr_pq ? AMF_VIDEO_CONVERTER_COLOR_PROFILE_2020 : AMF_VIDEO_CONVERTER_COLOR_PROFILE_709;
    amf_int64 transfer = cfg->hdr_pq ? AMF_COLOR_TRANSFER_CHARACTERISTIC_SMPTE2084 : AMF_COLOR_TRANSFER_CHARACTERISTIC_BT709;
    amf_int64 primaries = cfg->hdr_pq ? AMF_COLOR_PRIMARIES_BT2020 : AMF_COLOR_PRIMARIES_BT709;
    amf_int64 matrix = cfg->hdr_pq ? AMF_COLOR_MATRIX_COEFF_BT_2020_NCL : AMF_COLOR_MATRIX_COEFF_BT_709;

    // Usage MUST be set first: AMF resets other properties to usage defaults.
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_USAGE, AMF_VIDEO_ENCODER_HEVC_USAGE_ULTRA_LOW_LATENCY, &r);
    if (r != AMF_OK) return r;

    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET,
        speed ? AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET_SPEED : AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET_BALANCED, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_PROFILE,
        depth == 8u ? AMF_VIDEO_ENCODER_HEVC_PROFILE_MAIN : AMF_VIDEO_ENCODER_HEVC_PROFILE_MAIN_10, &r);
    if (r != AMF_OK) return r;
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_COLOR_BIT_DEPTH,
        depth == 8u ? AMF_COLOR_BIT_DEPTH_8 : AMF_COLOR_BIT_DEPTH_10, NULL);
    amf_set_size(enc, AMF_VIDEO_ENCODER_HEVC_FRAMESIZE, (amf_int32)cfg->width, (amf_int32)cfg->height, &r);
    if (r != AMF_OK) return r;
    amf_set_rate(enc, AMF_VIDEO_ENCODER_HEVC_FRAMERATE, cfg->fps ? cfg->fps : 60u, 1u, &r);
    if (r != AMF_OK) return r;

    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD, AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD_CBR, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_TARGET_BITRATE, (amf_int64)cfg->bitrate, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_PEAK_BITRATE, (amf_int64)cfg->bitrate, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_VBV_BUFFER_SIZE, (amf_int64)vbv_size, NULL);
    amf_set_bool(enc, AMF_VIDEO_ENCODER_HEVC_FILLER_DATA_ENABLE, 0, NULL);
    amf_set_bool(enc, AMF_VIDEO_ENCODER_HEVC_LOWLATENCY_MODE, 1, NULL);
    amf_set_bool(enc, AMF_VIDEO_ENCODER_HEVC_PRE_ANALYSIS_ENABLE, 0, NULL);
    amf_set_bool(enc, AMF_VIDEO_ENCODER_HEVC_ENABLE_VBAQ, 1, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_GOP_SIZE, 0, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_NUM_GOPS_PER_IDR, 0, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE, AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE_IDR_ALIGNED, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_QUERY_TIMEOUT, RM_AMF_POLL_MS, NULL);

    // Limited/studio range matching convert.hlsl.
    amf_set_bool(enc, AMF_VIDEO_ENCODER_HEVC_INPUT_FULL_RANGE_COLOR, 0, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_OUTPUT_FULL_RANGE_COLOR, AMF_VIDEO_ENCODER_HEVC_NOMINAL_RANGE_STUDIO, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_INPUT_COLOR_PROFILE, color_profile, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PROFILE, color_profile, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_INPUT_TRANSFER_CHARACTERISTIC, transfer, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_OUTPUT_TRANSFER_CHARACTERISTIC, transfer, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_INPUT_COLOR_PRIMARIES, primaries, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PRIMARIES, primaries, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_INPUT_MATRIX_COEFF, matrix, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_OUTPUT_MATRIX_COEFF, matrix, NULL);

    if (hdr_buf) {
        amf_set_buf_prop_comp(enc, AMF_VIDEO_ENCODER_HEVC_INPUT_HDR_METADATA, hdr_buf);
    }

    amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_MAX_LTR_FRAMES, (amf_int64)ltr_count, NULL);
    if (ltr_count > 0) {
        amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_LTR_MODE, AMF_VIDEO_ENCODER_HEVC_LTR_MODE_KEEP_UNUSED, NULL);
        amf_set_int64(enc, AMF_VIDEO_ENCODER_HEVC_MAX_NUM_REFRAMES, (amf_int64)(ltr_count + 1u), NULL);
    }
    return AMF_OK;
}

static AMF_RESULT amf_configure_av1(AMFComponent *enc, const rm_amf_cfg *cfg, uint32_t depth, uint32_t vbv_size, uint32_t ltr_count, AMFBuffer *hdr_buf) {
    AMF_RESULT r = AMF_OK;
    uint64_t pixels = (uint64_t)cfg->width * (uint64_t)cfg->height;
    int speed = cfg->gaming || pixels >= 8000000ull || cfg->fps > 90u;
    amf_int64 color_profile = cfg->hdr_pq ? AMF_VIDEO_CONVERTER_COLOR_PROFILE_2020 : AMF_VIDEO_CONVERTER_COLOR_PROFILE_709;
    amf_int64 transfer = cfg->hdr_pq ? AMF_COLOR_TRANSFER_CHARACTERISTIC_SMPTE2084 : AMF_COLOR_TRANSFER_CHARACTERISTIC_BT709;
    amf_int64 primaries = cfg->hdr_pq ? AMF_COLOR_PRIMARIES_BT2020 : AMF_COLOR_PRIMARIES_BT709;
    amf_int64 matrix = cfg->hdr_pq ? AMF_COLOR_MATRIX_COEFF_BT_2020_NCL : AMF_COLOR_MATRIX_COEFF_BT_709;

    // Usage MUST be set first: AMF resets other properties to usage defaults.
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_USAGE, AMF_VIDEO_ENCODER_AV1_USAGE_ULTRA_LOW_LATENCY, &r);
    if (r != AMF_OK) return r;

    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET,
        speed ? AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET_SPEED : AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET_BALANCED, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_ENCODING_LATENCY_MODE,
        AMF_VIDEO_ENCODER_AV1_ENCODING_LATENCY_MODE_LOWEST_LATENCY, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_PROFILE, AMF_VIDEO_ENCODER_AV1_PROFILE_MAIN, &r);
    if (r != AMF_OK) return r;
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_COLOR_BIT_DEPTH,
        depth == 8u ? AMF_COLOR_BIT_DEPTH_8 : AMF_COLOR_BIT_DEPTH_10, NULL);
    amf_set_size(enc, AMF_VIDEO_ENCODER_AV1_FRAMESIZE, (amf_int32)cfg->width, (amf_int32)cfg->height, &r);
    if (r != AMF_OK) return r;
    amf_set_rate(enc, AMF_VIDEO_ENCODER_AV1_FRAMERATE, cfg->fps ? cfg->fps : 60u, 1u, &r);
    if (r != AMF_OK) return r;
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_ALIGNMENT_MODE, AMF_VIDEO_ENCODER_AV1_ALIGNMENT_MODE_NO_RESTRICTIONS, NULL);

    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD, AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD_CBR, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_TARGET_BITRATE, (amf_int64)cfg->bitrate, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_PEAK_BITRATE, (amf_int64)cfg->bitrate, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_VBV_BUFFER_SIZE, (amf_int64)vbv_size, NULL);
    amf_set_bool(enc, AMF_VIDEO_ENCODER_AV1_FILLER_DATA, 0, NULL);
    amf_set_bool(enc, AMF_VIDEO_ENCODER_AV1_PRE_ANALYSIS_ENABLE, 0, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_AQ_MODE, AMF_VIDEO_ENCODER_AV1_AQ_MODE_CAQ, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_GOP_SIZE, 0, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_HEADER_INSERTION_MODE, AMF_VIDEO_ENCODER_AV1_HEADER_INSERTION_MODE_KEY_FRAME_ALIGNED, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_QUERY_TIMEOUT, RM_AMF_POLL_MS, NULL);

    // Limited/studio range matching convert.hlsl.
    amf_set_bool(enc, AMF_VIDEO_ENCODER_AV1_INPUT_FULL_RANGE_COLOR, 0, NULL);
    amf_set_bool(enc, AMF_VIDEO_ENCODER_AV1_OUTPUT_FULL_RANGE_COLOR, 0, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_INPUT_COLOR_PROFILE, color_profile, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_OUTPUT_COLOR_PROFILE, color_profile, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_INPUT_TRANSFER_CHARACTERISTIC, transfer, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_OUTPUT_TRANSFER_CHARACTERISTIC, transfer, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_INPUT_COLOR_PRIMARIES, primaries, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_OUTPUT_COLOR_PRIMARIES, primaries, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_INPUT_MATRIX_COEFF, matrix, NULL);
    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_OUTPUT_MATRIX_COEFF, matrix, NULL);

    if (hdr_buf) {
        amf_set_buf_prop_comp(enc, AMF_VIDEO_ENCODER_AV1_INPUT_HDR_METADATA, hdr_buf);
    }

    amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_MAX_LTR_FRAMES, (amf_int64)ltr_count, NULL);
    if (ltr_count > 0) {
        amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_LTR_MODE, AMF_VIDEO_ENCODER_AV1_LTR_MODE_KEEP_UNUSED, NULL);
        amf_set_int64(enc, AMF_VIDEO_ENCODER_AV1_MAX_NUM_REFRAMES, (amf_int64)(ltr_count + 1u), NULL);
    }
    return AMF_OK;
}

static void amf_sleep_ms(uint32_t ms) {
#ifdef _WIN32
    Sleep(ms);
#else
    (void)ms;
#endif
}

static int amf_copy_output(rm_amf *e, AMFData *data, const uint8_t **out_data, uint32_t *out_size, int *key, uint32_t *long_term) {
    AMFBuffer *buf = NULL;
    AMFGuid iid = IID_AMFBuffer();
    AMF_RESULT r = data->pVtbl->QueryInterface(data, &iid, (void **)&buf);
    if (r != AMF_OK || !buf) {
        amf_set_err(e, "query output buffer", r != AMF_OK ? r : AMF_NO_INTERFACE);
        return -1;
    }
    amf_size sz = buf->pVtbl->GetSize(buf);
    void *src = buf->pVtbl->GetNative(buf);
    if (!src || sz == 0) {
        buf->pVtbl->Release(buf);
        snprintf(e->err, sizeof e->err, "AMF returned an empty buffer");
        return -1;
    }
    if (sz > e->out_cap) {
        size_t new_cap = sz < 65536u ? 65536u : (size_t)sz;
        uint8_t *grown = (uint8_t *)realloc(e->out, new_cap);
        if (!grown) {
            buf->pVtbl->Release(buf);
            snprintf(e->err, sizeof e->err, "out of memory growing AMF output buffer");
            return -1;
        }
        e->out = grown;
        e->out_cap = new_cap;
    }
    memcpy(e->out, src, sz);
    *out_data = e->out;
    *out_size = (uint32_t)sz;

    amf_int64 ftype = -1;
    if (e->av1) {
        if (amf_buf_get_int64(buf, AMF_VIDEO_ENCODER_AV1_OUTPUT_FRAME_TYPE, &ftype)) {
            *key = (ftype == AMF_VIDEO_ENCODER_AV1_OUTPUT_FRAME_TYPE_KEY) ? 1 : 0;
        } else {
            *key = 0;
        }
    } else {
        if (amf_buf_get_int64(buf, AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE, &ftype)) {
            *key = (ftype == AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE_IDR) ? 1 : 0;
        } else {
            *key = 0;
        }
    }

    uint32_t lt = 0;
    amf_int64 marked = -1;
    amf_int64 ref_mask = 0;
    if (e->long_term > 0) {
        const wchar_t *mark_key = e->av1 ? AMF_VIDEO_ENCODER_AV1_OUTPUT_MARKED_LTR_INDEX : AMF_VIDEO_ENCODER_HEVC_OUTPUT_MARKED_LTR_INDEX;
        const wchar_t *ref_key = e->av1 ? AMF_VIDEO_ENCODER_AV1_OUTPUT_REFERENCED_LTR_INDEX_BITFIELD : AMF_VIDEO_ENCODER_HEVC_OUTPUT_REFERENCED_LTR_INDEX_BITFIELD;
        if (amf_buf_get_int64(buf, mark_key, &marked) && marked >= 0 && marked < (amf_int64)e->long_term) {
            lt |= (1u << 31) | (((uint32_t)marked & 0xffu) << 16);
        }
        if (amf_buf_get_int64(buf, ref_key, &ref_mask) && ref_mask > 0) {
            lt |= ((uint32_t)ref_mask & 0xffffu);
        }
    }
    *long_term = lt;

    buf->pVtbl->Release(buf);
    return 0;
}

static void amf_drain_one(rm_amf *e) {
    AMFData *data = NULL;
    if (e->encoder->pVtbl->QueryOutput(e->encoder, &data) == AMF_OK && data) {
        data->pVtbl->Release(data);
    }
}

void rm_amf_close(rm_amf *e) {
    if (!e) return;
    if (e->encoder) {
        e->encoder->pVtbl->Terminate(e->encoder);
        e->encoder->pVtbl->Release(e->encoder);
        e->encoder = NULL;
    }
    if (e->hdr_buf) {
        e->hdr_buf->pVtbl->Release(e->hdr_buf);
        e->hdr_buf = NULL;
    }
    if (e->context) {
        e->context->pVtbl->Terminate(e->context);
        e->context->pVtbl->Release(e->context);
        e->context = NULL;
    }
    free(e->out);
    e->out = NULL;
#ifdef _WIN32
    if (e->owns_dll && e->dll) {
        FreeLibrary(e->dll);
        e->dll = NULL;
    }
#endif
    free(e);
}

static rm_amf *amf_init_with_factory(AMFFactory *factory, uint64_t rt_ver, void *d3d11_device, const rm_amf_cfg *cfg, char *err, int errlen) {
    rm_amf *e = (rm_amf *)calloc(1, sizeof *e);
    if (!e) {
        snprintf(err, errlen, "out of memory");
        return NULL;
    }
    e->factory = factory;
    e->av1 = cfg->codec == 1u;
    e->depth_used = rm_amf_resolve_depth(cfg->depth, cfg->hdr_pq);
    e->bitrate = cfg->bitrate;
    e->vbv_div = cfg->rate_buffer_div ? cfg->rate_buffer_div : (cfg->fps ? cfg->fps : 60u);

    AMF_RESULT r = factory->pVtbl->CreateContext(factory, &e->context);
    if (r != AMF_OK || !e->context) {
        amf_set_err(e, "CreateContext", r);
        snprintf(err, errlen, "%s", e->err);
        rm_amf_close(e);
        return NULL;
    }

    r = e->context->pVtbl->InitDX11(e->context, d3d11_device, AMF_DX11_1);
    if (r != AMF_OK) {
        r = e->context->pVtbl->InitDX11(e->context, d3d11_device, AMF_DX11_0);
    }
    if (r != AMF_OK) {
        amf_set_err(e, "InitDX11", r);
        snprintf(err, errlen, "%s", e->err);
        rm_amf_close(e);
        return NULL;
    }

    const wchar_t *comp_id = e->av1 ? AMFVideoEncoder_AV1 : AMFVideoEncoder_HEVC;
    r = factory->pVtbl->CreateComponent(factory, e->context, comp_id, &e->encoder);
    if (r != AMF_OK || !e->encoder) {
        amf_set_err(e, e->av1 ? "CreateComponent(AV1)" : "CreateComponent(HEVC)", r);
        snprintf(err, errlen, "%s", e->err);
        rm_amf_close(e);
        return NULL;
    }

    e->hdr_buf = amf_alloc_hdr_buffer(e->context, cfg);

    uint32_t max_ltr = amf_query_max_ltr(e->encoder, e->av1);
    uint32_t ltr = cfg->long_term > RM_AMF_MAX_LTR ? RM_AMF_MAX_LTR : cfg->long_term;
    if (ltr > max_ltr) ltr = max_ltr;

    uint32_t vbv_size = rm_amf_calc_vbv_size(cfg->bitrate, cfg->fps, e->vbv_div);
    AMF_SURFACE_FORMAT fmt = e->depth_used == 8u ? AMF_SURFACE_NV12 : AMF_SURFACE_P010;

    r = e->av1
        ? amf_configure_av1(e->encoder, cfg, e->depth_used, vbv_size, ltr, e->hdr_buf)
        : amf_configure_hevc(e->encoder, cfg, e->depth_used, vbv_size, ltr, e->hdr_buf);
    if (r != AMF_OK) {
        amf_set_err(e, "configure", r);
        snprintf(err, errlen, "%s", e->err);
        rm_amf_close(e);
        return NULL;
    }

    r = e->encoder->pVtbl->Init(e->encoder, fmt, (amf_int32)cfg->width, (amf_int32)cfg->height);
    if (r != AMF_OK && ltr > 0) {
        // Retry once without LTR for drivers/GPUs that refuse user-managed LTR.
        ltr = 0;
        if (e->av1) {
            amf_set_int64(e->encoder, AMF_VIDEO_ENCODER_AV1_MAX_LTR_FRAMES, 0, NULL);
        } else {
            amf_set_int64(e->encoder, AMF_VIDEO_ENCODER_HEVC_MAX_LTR_FRAMES, 0, NULL);
        }
        r = e->encoder->pVtbl->Init(e->encoder, fmt, (amf_int32)cfg->width, (amf_int32)cfg->height);
    }
    if (r != AMF_OK) {
        amf_set_err(e, "Init", r);
        snprintf(err, errlen, "%s", e->err);
        rm_amf_close(e);
        return NULL;
    }

    e->long_term = ltr;
    unsigned maj = (unsigned)AMF_GET_MAJOR_VERSION(rt_ver);
    unsigned min = (unsigned)AMF_GET_MINOR_VERSION(rt_ver);
    unsigned rel = (unsigned)AMF_GET_SUBMINOR_VERSION(rt_ver);
    if (ltr > 0) {
        snprintf(err, errlen, "AMF %s %u-bit (amfrt %u.%u.%u, %u LTR)",
            e->av1 ? "AV1" : "HEVC", e->depth_used, maj, min, rel, ltr);
    } else {
        snprintf(err, errlen, "AMF %s %u-bit (amfrt %u.%u.%u)",
            e->av1 ? "AV1" : "HEVC", e->depth_used, maj, min, rel);
    }
    return e;
}

rm_amf *rm_amf_open_d3d11(void *d3d11_device, const rm_amf_cfg *cfg, char *err, int errlen) {
    if (!cfg || !d3d11_device) {
        snprintf(err, errlen, "AMF: invalid device or config");
        return NULL;
    }
#ifndef _WIN32
    (void)amf_init_with_factory;
    snprintf(err, errlen, "AMD AMF is only supported on Windows");
    return NULL;
#else
    HMODULE dll = GetModuleHandleW(AMF_DLL_NAME);
    int owns_dll = 0;
    if (!dll) {
        dll = LoadLibraryW(AMF_DLL_NAME);
        if (!dll) {
            snprintf(err, errlen, "AMF runtime %s not found", AMF_DLL_NAMEA);
            return NULL;
        }
        owns_dll = 1;
    }

    AMFQueryVersion_Fn query_ver = (AMFQueryVersion_Fn)GetProcAddress(dll, AMF_QUERY_VERSION_FUNCTION_NAME);
    AMFInit_Fn init_fn = (AMFInit_Fn)GetProcAddress(dll, AMF_INIT_FUNCTION_NAME);
    if (!query_ver || !init_fn) {
        if (owns_dll) FreeLibrary(dll);
        snprintf(err, errlen, "AMF runtime %s is missing AMFQueryVersion/AMFInit", AMF_DLL_NAMEA);
        return NULL;
    }

    amf_uint64 rt_ver = 0;
    AMF_RESULT vr = query_ver(&rt_ver);
    AMFFactory *factory = NULL;
    AMF_RESULT ir = init_fn(AMF_FULL_VERSION, &factory);
    if (ir != AMF_OK && vr == AMF_OK && rt_ver != 0 && rt_ver != AMF_FULL_VERSION) {
        factory = NULL;
        ir = init_fn(rt_ver, &factory);
    }
    if (ir != AMF_OK || !factory) {
        if (owns_dll) FreeLibrary(dll);
        snprintf(err, errlen, "AMFInit failed (result %d, runtime %llu.%llu.%llu)",
            (int)ir,
            (unsigned long long)AMF_GET_MAJOR_VERSION(rt_ver),
            (unsigned long long)AMF_GET_MINOR_VERSION(rt_ver),
            (unsigned long long)AMF_GET_SUBMINOR_VERSION(rt_ver));
        return NULL;
    }

    rm_amf *e = amf_init_with_factory(factory, vr == AMF_OK ? rt_ver : AMF_FULL_VERSION, d3d11_device, cfg, err, errlen);
    if (!e) {
        if (owns_dll) FreeLibrary(dll);
        return NULL;
    }
    e->dll = dll;
    e->owns_dll = owns_dll;
    return e;
#endif
}

int rm_amf_register_d3d11(rm_amf *e, void *texture) {
    if (!e || !texture) return -1;
    if (e->n_inputs >= RM_AMF_MAX_INPUTS) {
        snprintf(e->err, sizeof e->err, "AMF: too many registered textures");
        return -1;
    }
    e->inputs[e->n_inputs] = texture;
    return e->n_inputs++;
}

int rm_amf_encode(rm_amf *e, int idx, uint64_t timestamp, int force_idr, int mark, uint32_t use, const uint8_t **data, uint32_t *size, int *key, uint32_t *long_term) {
    if (!e || idx < 0 || idx >= e->n_inputs) {
        if (e) snprintf(e->err, sizeof e->err, "AMF encode: invalid input %d", idx);
        return -1;
    }
    AMFSurface *surf = NULL;
    AMF_RESULT r = e->context->pVtbl->CreateSurfaceFromDX11Native(e->context, e->inputs[idx], &surf, NULL);
    if (r != AMF_OK || !surf) {
        amf_set_err(e, "CreateSurfaceFromDX11Native", r);
        return -1;
    }

    surf->pVtbl->SetPts(surf, (amf_pts)timestamp);
    int send_hdr = (force_idr || !e->sent_first) ? 1 : 0;

    if (e->av1) {
        if (force_idr) {
            amf_surf_set_int64(surf, AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE, AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE_KEY);
            amf_surf_set_bool(surf, AMF_VIDEO_ENCODER_AV1_FORCE_INSERT_SEQUENCE_HEADER, 1);
        }
        if (e->hdr_buf && send_hdr) {
            amf_set_buf_prop_surf(surf, AMF_VIDEO_COLOR_HDR_METADATA, e->hdr_buf);
        }
        if (e->long_term > 0) {
            if (mark >= 0 && (uint32_t)mark < e->long_term) {
                amf_surf_set_int64(surf, AMF_VIDEO_ENCODER_AV1_MARK_CURRENT_WITH_LTR_INDEX, (amf_int64)mark);
            }
            if (use != 0) {
                amf_surf_set_int64(surf, AMF_VIDEO_ENCODER_AV1_FORCE_LTR_REFERENCE_BITFIELD, (amf_int64)use);
            }
        }
    } else {
        if (force_idr) {
            amf_surf_set_int64(surf, AMF_VIDEO_ENCODER_HEVC_FORCE_PICTURE_TYPE, AMF_VIDEO_ENCODER_HEVC_PICTURE_TYPE_IDR);
            amf_surf_set_bool(surf, AMF_VIDEO_ENCODER_HEVC_INSERT_HEADER, 1);
        }
        if (e->hdr_buf && send_hdr) {
            amf_set_buf_prop_surf(surf, AMF_VIDEO_ENCODER_HEVC_INPUT_HDR_METADATA, e->hdr_buf);
        }
        if (e->long_term > 0) {
            if (mark >= 0 && (uint32_t)mark < e->long_term) {
                amf_surf_set_int64(surf, AMF_VIDEO_ENCODER_HEVC_MARK_CURRENT_WITH_LTR_INDEX, (amf_int64)mark);
            }
            if (use != 0) {
                amf_surf_set_int64(surf, AMF_VIDEO_ENCODER_HEVC_FORCE_LTR_REFERENCE_BITFIELD, (amf_int64)use);
            }
        }
    }

    int rc = -1;
    int submit_tries = 0;
    do {
        r = e->encoder->pVtbl->SubmitInput(e->encoder, (AMFData *)surf);
        if (r == AMF_INPUT_FULL) {
            amf_drain_one(e);
            amf_sleep_ms(1);
        }
    } while (r == AMF_INPUT_FULL && ++submit_tries < 50);

    if (r != AMF_OK) {
        amf_set_err(e, "SubmitInput", r);
        goto out;
    }
    e->sent_first = 1;

    AMFData *out_data_obj = NULL;
    int poll_tries = 0;
    do {
        r = e->encoder->pVtbl->QueryOutput(e->encoder, &out_data_obj);
        if (r == AMF_REPEAT) {
            amf_sleep_ms(1);
        }
    } while (r == AMF_REPEAT && ++poll_tries < RM_AMF_POLL_MS);

    if (r != AMF_OK || !out_data_obj) {
        amf_set_err(e, "QueryOutput", r != AMF_OK ? r : AMF_FAIL);
        goto out;
    }

    rc = amf_copy_output(e, out_data_obj, data, size, key, long_term);
    out_data_obj->pVtbl->Release(out_data_obj);

out:
    surf->pVtbl->Release(surf);
    return rc;
}

int rm_amf_set_bitrate(rm_amf *e, uint32_t bitrate) {
    if (!e || !e->encoder || bitrate == 0) return -1;
    uint32_t vbv_size = rm_amf_calc_vbv_size(bitrate, 60u, e->vbv_div);
    AMF_RESULT r = AMF_OK;
    if (e->av1) {
        amf_set_int64(e->encoder, AMF_VIDEO_ENCODER_AV1_TARGET_BITRATE, (amf_int64)bitrate, &r);
        if (r == AMF_OK) amf_set_int64(e->encoder, AMF_VIDEO_ENCODER_AV1_PEAK_BITRATE, (amf_int64)bitrate, &r);
        amf_set_int64(e->encoder, AMF_VIDEO_ENCODER_AV1_VBV_BUFFER_SIZE, (amf_int64)vbv_size, NULL);
    } else {
        amf_set_int64(e->encoder, AMF_VIDEO_ENCODER_HEVC_TARGET_BITRATE, (amf_int64)bitrate, &r);
        if (r == AMF_OK) amf_set_int64(e->encoder, AMF_VIDEO_ENCODER_HEVC_PEAK_BITRATE, (amf_int64)bitrate, &r);
        amf_set_int64(e->encoder, AMF_VIDEO_ENCODER_HEVC_VBV_BUFFER_SIZE, (amf_int64)vbv_size, NULL);
    }
    if (r != AMF_OK) {
        amf_set_err(e, "set_bitrate", r);
        return -1;
    }
    e->bitrate = bitrate;
    return 0;
}

int rm_amf_invalidate(rm_amf *e, uint64_t timestamp) {
    (void)timestamp;
    if (!e || e->long_term == 0) return -1;
    return 0;
}

uint32_t rm_amf_short_term(rm_amf *e) {
    (void)e;
    return 0;
}

uint32_t rm_amf_long_term(rm_amf *e) {
    return e ? e->long_term : 0;
}

uint32_t rm_amf_depth(rm_amf *e) {
    return e ? e->depth_used : 0;
}

const char *rm_amf_error(rm_amf *e) {
    return e ? e->err : "AMF encoder is null";
}
