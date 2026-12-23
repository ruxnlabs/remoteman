// The driver's RGB texture to the encoder's 8- or 10-bit limited-range Y'CbCr, written straight
// into its input. Two kinds of picture come out:
//
// - SDR: BT.709 primaries, transfer and matrix. The same numbers as the Linux host's
//   crates/remoteman-gpu/shaders/convert.comp and convert_nv12.comp.
// - HDR (`pq_out`): BT.2020 primaries, the PQ transfer (SMPTE ST 2084, absolute nits) and the
//   BT.2020 non-constant-luminance matrix, as docs/PROTOCOL.md ("HDR") asks.
//
// What comes in is one of three: as painted (gamma-encoded sRGB, an 8- or 10-bit SDR desktop),
// linear light (a 16-bit float scRGB surface: BT.709 primaries, 1.0 = 80 nits), or HDR10
// (10-bit, already PQ with BT.2020 primaries).
//
// Three layouts come out:
// - 4:2:0 10-bit in a P010 texture (`convert_p010_cs` single-pass compute, or 2-pass `luma` +
//   `chroma` RTV fallback): each sample is 10 bits in the high end of 16, written as
//   (q << 6) / 65535 into R16_UNORM / R16G16_UNORM.
// - 4:2:0 8-bit SDR in an NV12 texture (`convert_nv12_cs` single-pass compute, or 2-pass
//   `luma_nv12` + `chroma_nv12` RTV fallback): limited-range BT.709 (Y 16..235, CbCr 16..240),
//   written as q / 255 into R8_UNORM / R8G8_UNORM (half the VRAM bandwidth of P010).
// - 4:4:4 10-bit R'G'B' as it is into an R10G10B10A2 texture (`rgb10`), which NVENC converts
//   itself: Direct3D has no planar 4:4:4 texture NVENC takes.

Texture2D<float4> src : register(t0);
// The pointer, for a picture that has it drawn in: RGBA, colour premultiplied, as painted.
Texture2D<float4> cursor_image : register(t1);

cbuffer Params : register(b0) {
    // 0: as painted (sRGB). 1: linear scRGB. 2: HDR10 (PQ, BT.2020).
    uint input_kind;
    // For SDR out from linear or HDR10 in: SDR white, in the input's units (scRGB) or nits.
    float white;
    // 1: HDR out (PQ, BT.2020).
    uint pq_out;
    // For HDR out from an SDR desktop: where its white goes, in nits.
    float sdr_white_nits;
    // The picture's height.
    uint height;
    // 1: draw the pointer, its top left corner at `pointer_at`, `pointer_size` big.
    uint pointer_on;
    int2 pointer_at;
    uint2 pointer_size;
    // The picture's width (used by the single-pass compute shader for bounds checks).
    uint width;
    uint unused;
};

float4 corner(uint id : SV_VertexID) : SV_Position {
    // One triangle that covers the target.
    float2 p = float2((id << 1) & 2, id & 2);
    return float4(p * float2(2, -2) + float2(-1, 1), 0, 1);
}

float3 srgb_encode(float3 c) {
    return lerp(12.92 * c, 1.055 * pow(max(c, 1e-6), 1.0 / 2.4) - 0.055, step(0.0031308, c));
}

float3 srgb_decode(float3 c) {
    return lerp(c / 12.92, pow(max((c + 0.055) / 1.055, 1e-6), 2.4), step(0.04045, c));
}

// Nits (0 to 10000) to PQ, and back.
float3 pq_encode(float3 nits) {
    float3 y = pow(saturate(nits / 10000.0), 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * y) / (1.0 + 18.6875 * y), 78.84375);
}

float3 pq_decode(float3 e) {
    float3 p = pow(saturate(e), 1.0 / 78.84375);
    return 10000.0 * pow(max(p - 0.8359375, 0.0) / (18.8515625 - 18.6875 * p), 1.0 / 0.1593017578125);
}

// Linear BT.709 primaries to BT.2020 (ITU-R BT.2087), and back.
static const float3x3 TO_2020 = { 0.6274, 0.3293, 0.0433, 0.0691, 0.9195, 0.0114, 0.0164, 0.0880, 0.8956 };
static const float3x3 TO_709 = { 1.6605, -0.5876, -0.0728, -0.1246, 1.1329, -0.0083, -0.0182, -0.1006, 1.1187 };

// The picture's non-linear R'G'B' at a pixel, in the output's colours.
float3 picture_out(int2 p) {
    float3 c = src.Load(int3(p, 0)).rgb;
    if (pq_out != 0) {
        if (input_kind == 2) return saturate(c);
        float3 nits = input_kind == 1 ? c * 80.0 : srgb_decode(saturate(c)) * sdr_white_nits;
        return pq_encode(max(mul(TO_2020, nits), 0.0));
    }
    if (input_kind == 1) return srgb_encode(saturate(c / white));
    if (input_kind == 2) return srgb_encode(saturate(mul(TO_709, pq_decode(c)) / white));
    return saturate(c);
}

// The picture's non-linear R'G'B' at a pixel, in the output's colours, with the pointer over
// it where it is drawn in.
float3 rgb_out(int2 p) {
    float3 under = picture_out(p);
    int2 q = p - pointer_at;
    if (pointer_on == 0 || q.x < 0 || q.y < 0 || q.x >= (int)pointer_size.x || q.y >= (int)pointer_size.y) return under;
    float4 c = cursor_image.Load(int3(q, 0));
    if (c.a <= 0.0) return under;
    float3 straight = saturate(c.rgb / c.a);
    // An SDR colour, as painted: in an HDR picture it sits where SDR white does.
    float3 over = pq_out != 0 ? pq_encode(max(mul(TO_2020, srgb_decode(straight) * sdr_white_nits), 0.0)) : straight;
    return lerp(under, over, c.a);
}


float3 ycc(int2 p) {
    float3 rgb = rgb_out(p);
    // Kr and Kb: BT.2020's for HDR out, BT.709's otherwise.
    float2 k = pq_out != 0 ? float2(0.2627, 0.0593) : float2(0.2126, 0.0722);
    float y = dot(rgb, float3(k.x, 1.0 - k.x - k.y, k.y));
    return float3(y, (rgb.b - y) / (2.0 * (1.0 - k.y)), (rgb.r - y) / (2.0 * (1.0 - k.x)));
}

float luma_code(float y) {
    uint q = (uint)clamp(64.0 + 876.0 * y + 0.5, 0.0, 1023.0);
    return float(q << 6) / 65535.0;
}

float chroma_code(float c) {
    uint q = (uint)clamp(512.0 + 896.0 * c + 0.5, 0.0, 1023.0);
    return float(q << 6) / 65535.0;
}

float luma_code_8(float y) {
    uint q = (uint)clamp(16.0 + 219.0 * y + 0.5, 0.0, 255.0);
    return float(q) / 255.0;
}

float chroma_code_8(float c) {
    uint q = (uint)clamp(128.0 + 224.0 * c + 0.5, 0.0, 255.0);
    return float(q) / 255.0;
}

float luma(float4 at : SV_Position) : SV_Target {
    return luma_code(ycc(int2(at.xy)).x);
}

float2 chroma(float4 at : SV_Position) : SV_Target {
    int2 p = int2(at.xy) * 2;
    float2 m = (ycc(p).yz + ycc(p + int2(1, 0)).yz + ycc(p + int2(0, 1)).yz + ycc(p + int2(1, 1)).yz) * 0.25;
    return float2(chroma_code(m.x), chroma_code(m.y));
}

float luma_nv12(float4 at : SV_Position) : SV_Target {
    return luma_code_8(ycc(int2(at.xy)).x);
}

float2 chroma_nv12(float4 at : SV_Position) : SV_Target {
    int2 p = int2(at.xy) * 2;
    float2 m = (ycc(p).yz + ycc(p + int2(1, 0)).yz + ycc(p + int2(0, 1)).yz + ycc(p + int2(1, 1)).yz) * 0.25;
    return float2(chroma_code_8(m.x), chroma_code_8(m.y));
}



// 10-bit R'G'B' as it is, for an encoder that converts to 4:4:4 itself (an R10G10B10A2 target).
float4 rgb10(float4 at : SV_Position) : SV_Target {
    return float4(rgb_out(int2(at.xy)), 1.0);
}

// Single-pass P010 conversion: each thread handles one 2x2 pixel block, reading the 4 source
// pixels once and running ycc() (including PQ/BT.2020 math for HDR) once per pixel instead of
// twice across separate luma and chroma raster passes.
RWTexture2D<unorm float> out_luma : register(u0);
RWTexture2D<unorm float2> out_chroma : register(u1);

[numthreads(8, 8, 1)]
void convert_p010_cs(uint3 tid : SV_DispatchThreadID) {
    uint2 block = tid.xy;
    uint2 p = block * 2;
    if (p.x + 1 >= width || p.y + 1 >= height) return;

    int2 p00 = int2(p);
    float3 c00 = ycc(p00);
    float3 c10 = ycc(p00 + int2(1, 0));
    float3 c01 = ycc(p00 + int2(0, 1));
    float3 c11 = ycc(p00 + int2(1, 1));

    out_luma[p] = luma_code(c00.x);
    out_luma[p + uint2(1, 0)] = luma_code(c10.x);
    out_luma[p + uint2(0, 1)] = luma_code(c01.x);
    out_luma[p + uint2(1, 1)] = luma_code(c11.x);

    float2 m = (c00.yz + c10.yz + c01.yz + c11.yz) * 0.25;
    out_chroma[block] = float2(chroma_code(m.x), chroma_code(m.y));
}

// Single-pass 8-bit NV12 SDR conversion: each thread handles one 2x2 pixel block, reading the 4
// source pixels once, computing BT.709 limited-range Y'CbCr, and writing 4x R8_UNORM luma samples
// and 1 averaged R8G8_UNORM CbCr pair (half the VRAM bandwidth of P010).
[numthreads(8, 8, 1)]
void convert_nv12_cs(uint3 tid : SV_DispatchThreadID) {
    uint2 block = tid.xy;
    uint2 p = block * 2;
    if (p.x + 1 >= width || p.y + 1 >= height) return;

    int2 p00 = int2(p);
    float3 c00 = ycc(p00);
    float3 c10 = ycc(p00 + int2(1, 0));
    float3 c01 = ycc(p00 + int2(0, 1));
    float3 c11 = ycc(p00 + int2(1, 1));

    out_luma[p] = luma_code_8(c00.x);
    out_luma[p + uint2(1, 0)] = luma_code_8(c10.x);
    out_luma[p + uint2(0, 1)] = luma_code_8(c01.x);
    out_luma[p + uint2(1, 1)] = luma_code_8(c11.x);

    float2 m = (c00.yz + c10.yz + c01.yz + c11.yz) * 0.25;
    out_chroma[block] = float2(chroma_code_8(m.x), chroma_code_8(m.y));
}
