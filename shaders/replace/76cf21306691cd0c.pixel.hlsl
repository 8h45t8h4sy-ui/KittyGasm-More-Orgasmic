// 76cf21306691cd0c, pixel: PS_BlitHDRACES_8811c139_Wrapped (HDR10 / scRGB / SDR output blit).
// Native HDR calibration fix: runs after PS_Composite* and PS_BlitUISDRToBackbuffer, before
// frame generation (DLSS-G / FSR-FG / XeSS-FG).
//
// Interface (matches translation 1:1):
// - b0, space0: UserData (12 dwords): ud[2].x = slot 0 table (tabA)
// - t252, space1: descriptor table slot lists
// - t253, space1: per-slot raw buffer view byte shifts
// - s0, space0: immediate static sampler
// - ISG1: SV_Position0 (reg 0, xyzw, noperspective, xy used),
//         COLOR0 (reg 1, xyzw, linear),
//         TEXCOORD0 (reg 2, xy, linear, xy used)
// - OSG1: SV_Target0 (reg 0, xyzw)
//
// Live calibration parameters (ResourceDescriptorHeap[HEAP_VIEW_SLOT + 3]):
//   dword 0: magic (0x48445231 = 'HDR1')
//   dword 1: flags (bit 0 = fix enabled && HDR10 active)
//   dword 2: peak_nits (float, auto from Windows DXGI HDR or manual override)
//   dword 3: paper_white_nits (float, default 203.0 ITU-R BT.2408)
//   dword 4: ui_white_nits (float, default 203.0)
//   dword 5: tonemap_mode (0 = Neutwo, 1 = Soft Knee, 2 = DICE, 3 = Passthrough)
//   dword 6: black_floor_nits (float, default 0.0)
//   dword 7: contrast (float, default 1.0)
//   dword 8: saturation (float, default 1.0)
//   dword 9: shoulder_start (float, default 0.65)

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[3];
};

ByteAddressBuffer t_tables : register(t252, space1);
ByteAddressBuffer t_shifts : register(t253, space1);
SamplerState s0 : register(s0, space0);

static const uint HDR_PARAMS_SLOT = HEAP_VIEW_SLOT + 3u;
static const uint SHIFT_MAX_SLOT  = 2097151u;
static const uint RAW_MAX_OFFSET  = 2147483584u;
static const uint HDR_MAGIC       = 0x48445231u;

static const float3 AP1_LUMA    = float3(0.2722287178f, 0.6740816832f, 0.05368952081f);
static const float3 BT2020_LUMA = float3(0.2627002120f, 0.6779980715f, 0.0593017165f);

uint table_word(uint table_base, uint byte_off)
{
    return t_tables.Load(((table_base + byte_off) >> 5u) << 2u);
}

uint view_slot(uint table_base, uint byte_off)
{
    return min(table_word(table_base, byte_off), NULL_SLOT);
}

ByteAddressBuffer open_cbv(uint table_base, uint byte_off, out uint base_off)
{
    uint w = table_word(table_base, byte_off);
    bool hi = (w >> 31u) != 0u;
    base_off = hi ? (w << 4u) : 0u;
    uint slot = min(hi ? HEAP_VIEW_SLOT : w, NULL_SLOT);
    ByteAddressBuffer buf = ResourceDescriptorHeap[slot];
    return buf;
}

ByteAddressBuffer open_raw(uint table_base, uint byte_off, out uint base_off)
{
    uint w = table_word(table_base, byte_off);
    bool hi = (w >> 31u) != 0u;
    base_off = hi ? (w << 4u) : t_shifts.Load(min(w, SHIFT_MAX_SLOT) << 2u);
    uint slot = min(hi ? HEAP_VIEW_SLOT : w, NULL_SLOT);
    ByteAddressBuffer buf = ResourceDescriptorHeap[slot];
    return buf;
}

float3 linear_to_pq(float3 nits)
{
    float3 y = max(nits, 0.0f) * 0.0001f;
    float3 p = pow(y, 0.1593017578125f);
    return pow((0.8359375f + 18.8515625f * p) / (1.0f + 18.6875f * p), 78.84375f);
}

float apply_srgb_piecewise(float v, float gamma, float offset)
{
    float thresh = pow((offset * gamma) / ((offset + 1.0f) * (gamma - 1.0f)), gamma);
    if (v < thresh)
    {
        float slope = pow((gamma - 1.0f) / offset, gamma - 1.0f) * pow((offset + 1.0f) / gamma, gamma);
        return v * slope;
    }
    return (offset + 1.0f) * pow(max(v, 0.0f), rcp(gamma)) - offset;
}

float apply_rolloff(float y, float peak, float shoulderStart, uint mode)
{
    float knee = peak * clamp(shoulderStart, 0.25f, 0.95f);
    if (y <= knee)
    {
        return y;
    }
    if (mode == 3u)
    {
        return min(y, peak);
    }
    float h = max(1.0f, peak - knee);
    float e = y - knee;
    float x = e / h;
    if (mode == 1u)
    {
        // Soft-knee exponential roll-off (C1-continuous at knee).
        return knee + h * (1.0f - exp(-x));
    }
    if (mode == 2u)
    {
        // DICE / hyperbolic tangent roll-off (C1-continuous at knee).
        return knee + h * tanh(x);
    }
    // Mode 0 (default): Neutwo (RenoDX) — punchy, C1-continuous, hue-preserving roll-off.
    return knee + e * rsqrt(1.0f + x * x);
}

float3 limit_bt2020_peak(float3 rgb, float peak)
{
    rgb = max(rgb, 0.0f);
    float m = max(rgb.r, max(rgb.g, rgb.b));
    if (m <= peak)
    {
        return rgb;
    }
    float luma = min(dot(rgb, BT2020_LUMA), peak);
    float denom = max(m - luma, 1e-6f);
    float t = saturate((peak - luma) / denom);
    return lerp(luma.xxx, rgb, t);
}

struct PSInput
{
    noperspective float4 svPos  : SV_Position; // reg 0
    linear        float4 color0 : COLOR0;      // reg 1 (unused, matches VS output layout)
    linear        float2 uv     : TEXCOORD0;   // reg 2
};

float4 main(PSInput inp) : SV_Target0
{
    const uint tabA = ud[2].x;

    // Sample post-composite AP1 linear HDR texture (tabA + 0x40).
    Texture2D<float4> sceneTex = ResourceDescriptorHeap[view_slot(tabA, 64u)];
    float4 src = sceneTex.SampleLevel(s0, inp.uv, 0.0f);

    // Open display/color-space raw buffer cb0 (tabA + 0x00) and HDR slider CBV cb1 (tabA + 0x60).
    uint cb0Base;
    ByteAddressBuffer cb0 = open_raw(tabA, 0u, cb0Base);
    uint cb1Base;
    ByteAddressBuffer cb1 = open_cbv(tabA, 96u, cb1Base);

    const uint2 modeFlags = cb0.Load2(min(cb0Base + 88u, RAW_MAX_OFFSET));
    const uint outMode = modeFlags.x;         // 0=gamma, 1=sRGB, 2=scRGB, 3=HDR10 PQ
    const uint adaptD60ToD65 = modeFlags.y;

    // Read live calibration parameters from reserved view-heap slot HEAP_VIEW_SLOT + 3.
    ByteAddressBuffer hdrBuf = ResourceDescriptorHeap[HDR_PARAMS_SLOT];
    const uint4 hdr0 = hdrBuf.Load4(0u);
    const bool fixActive = (hdr0.x == HDR_MAGIC) && ((hdr0.y & 1u) != 0u) && (outMode == 2u || outMode == 3u);

    float3 ap1;
    float peakNits = 1000.0f;

    [branch]
    if (fixActive)
    {
        const uint4 hdr1 = hdrBuf.Load4(16u);
        const uint2 hdr2 = hdrBuf.Load2(32u);

        peakNits               = max(asfloat(hdr0.z), 200.0f);
        const float paperWhite = max(asfloat(hdr0.w), 80.0f);
        const float uiWhite    = max(asfloat(hdr1.x), 80.0f);
        const uint  tmMode     = hdr1.y;
        const float blackFloor = max(asfloat(hdr1.z), 0.0f);
        const float contrast   = asfloat(hdr1.w);
        const float saturation = asfloat(hdr2.x);
        const float shoulder   = asfloat(hdr2.y);

        // 1. Bypass the title's black_pt lift and coupled gain/contrast transform.
        //    Scale canonical 350-nit ACES diffuse white to target paperWhite (default 203 nits).
        const float sceneGain = paperWhite / 350.0f;
        ap1 = max(src.rgb, 0.0f) * sceneGain;

        // 2. Decouple Paper White from Peak Brightness (display-agnostic & OLED ABL-friendly):
        //    PS_Composite's ACES LUT tops out near ~1000 raw nits even when in-game Max Brightness
        //    is raised. On low-peak displays (e.g. DisplayHDR 400), srcPeakScaled >= peakNits*1.15
        //    so no expansion occurs. On higher-peak displays (600-4000 nits), keep 0..specStart
        //    untouched and mid-bright clouds calm while smoothly expanding speculars toward peakNits.
        const float srcPeakScaled = 1000.0f * sceneGain;
        const float specStart = max(paperWhite, uiWhite);
        float y = dot(ap1, AP1_LUMA);
        if (srcPeakScaled < peakNits * 1.15f && y > specStart)
        {
            float boost = clamp((peakNits * 1.38f) / max(srcPeakScaled, 1.0f), 1.0f, 3.0f);
            float span = max(srcPeakScaled - specStart, specStart * 0.5f);
            float t = saturate((y - specStart) / span);
            float s = t * t * (3.0f - 2.0f * t);
            float expand = lerp(1.0f, boost, s * s);
            ap1 *= expand;
            y *= expand;
        }

        // 3. Optional residual LUT black-floor trim (default 0.000; 0.005 useful on dark-room OLED).
        if (blackFloor > 1e-6f && y > 0.0f)
        {
            float yClean = max(0.0f, y - blackFloor);
            ap1 *= yClean / max(y, 1e-6f);
            y = yClean;
        }

        // 4. Optional midtone contrast (pivoted at 18% of paperWhite) and AP1 saturation.
        if (abs(contrast - 1.0f) > 1e-4f && y > 1e-6f)
        {
            float mid = 0.18f * paperWhite;
            float yC = mid * pow(y / mid, contrast);
            ap1 *= yC / y;
            y = yC;
        }
        if (abs(saturation - 1.0f) > 1e-4f)
        {
            ap1 = max(0.0f, lerp(y.xxx, ap1, saturation));
            y = dot(ap1, AP1_LUMA);
        }

        // 5. Hue-preserving highlight roll-off to display peak (replaces Reinhard shoulder).
        if (y > 1e-6f)
        {
            float yOut = apply_rolloff(y, peakNits, shoulder, tmMode);
            ap1 *= yOut / y;
        }
    }
    else
    {
        // Vanilla title path (exact bit-faithful math).
        const float4 cb1_50 = asfloat(cb1.Load4(min(cb1Base + 80u, RAW_MAX_OFFSET)));
        const float  s0_maxNits = cb1_50.y; // +0x54
        const float  s2_knee    = cb1_50.w; // +0x5c
        const float  s1_reinh   = asfloat(cb1.Load(min(cb1Base + 96u, RAW_MAX_OFFSET)));  // +0x60
        const float  s10_black  = asfloat(cb1.Load(min(cb1Base + 120u, RAW_MAX_OFFSET))); // +0x78
        const float  s12_gain   = asfloat(cb1.Load(min(cb1Base + 140u, RAW_MAX_OFFSET))); // +0x8c
        const float  s11_contr  = asfloat(cb1.Load(min(cb1Base + 148u, RAW_MAX_OFFSET))); // +0x94

        ap1 = max(0.0f, mad(s11_contr, mad(s12_gain, src.rgb, -s10_black), s10_black));
        float luma = dot(ap1, AP1_LUMA);
        float knee = s0_maxNits * s2_knee;
        float range = max(1e-6f, s0_maxNits - knee);
        float excess = max(0.0f, luma - knee);
        float denom = mad(excess * rcp(range), s1_reinh, 1.0f);
        float compressed = mad(excess, rcp(denom), min(luma, knee));
        ap1 *= compressed * rcp(max(1e-6f, luma));
    }

    // ACES AP1 -> CIE XYZ (D60).
    float3 xyz;
    xyz.x = mad(0.1561876833f, ap1.b, mad(0.1340042055f, ap1.g, 0.6624541283f * ap1.r));
    xyz.y = mad(0.05368952081f, ap1.b, mad(0.6740816832f, ap1.g, 0.2722287178f * ap1.r));
    xyz.z = mad(1.010339022f, ap1.b, mad(0.004060729872f, ap1.g, -0.00557465991f * ap1.r));

    // Optional Bradford D60 -> D65 chromatic adaptation.
    [branch]
    if (adaptD60ToD65 != 0u)
    {
        float3 d65;
        d65.x = mad(0.01595330052f, xyz.z, mad(-0.006113269832f, xyz.y, 0.9872239828f * xyz.x));
        d65.y = mad(0.005330020096f, xyz.z, mad(1.001860023f, xyz.y, -0.007598360069f * xyz.x));
        d65.z = mad(1.081680059f, xyz.z, mad(-0.005095949862f, xyz.y, 0.003072570078f * xyz.x));
        xyz = d65;
    }

    // CIE XYZ -> Display primaries (BT.2020 in HDR10 mode) from cb0[0x00..0x24].
    const float4 m0 = asfloat(cb0.Load4(min(cb0Base + 0u, RAW_MAX_OFFSET)));
    const float4 m1 = asfloat(cb0.Load4(min(cb0Base + 16u, RAW_MAX_OFFSET)));
    const float  m2z = asfloat(cb0.Load(min(cb0Base + 32u, RAW_MAX_OFFSET)));

    float3 outRgb;
    outRgb.r = mad(m0.z, xyz.z, mad(m0.y, xyz.y, m0.x * xyz.x));
    outRgb.g = mad(m1.y, xyz.z, mad(m1.x, xyz.y, m0.w * xyz.x));
    outRgb.b = mad(m2z,  xyz.z, mad(m1.w, xyz.y, m1.z * xyz.x));

    // Output EOTF by mode.
    [branch]
    if (outMode == 3u)
    {
        if (fixActive)
        {
            outRgb = limit_bt2020_peak(outRgb, peakNits);
        }
        outRgb = linear_to_pq(outRgb);
    }
    else if (outMode == 2u)
    {
        const float3 scTail = asfloat(cb0.Load3(min(cb0Base + 68u, RAW_MAX_OFFSET)));
        const float4 s0m = asfloat(cb0.Load4(min(cb0Base + 36u, RAW_MAX_OFFSET)));
        const float4 s1m = asfloat(cb0.Load4(min(cb0Base + 52u, RAW_MAX_OFFSET)));
        if (fixActive)
        {
            outRgb = limit_bt2020_peak(outRgb, peakNits);
        }
        float3 scIn = max(0.0f, mad(outRgb, scTail.z - scTail.y, scTail.y));
        float3 scXyz;
        scXyz.x = mad(s0m.z, scIn.b, mad(s0m.y, scIn.g, s0m.x * scIn.r));
        scXyz.y = mad(s1m.y, scIn.b, mad(s1m.x, scIn.g, s0m.w * scIn.r));
        scXyz.z = mad(scTail.x, scIn.b, mad(s1m.w, scIn.g, s1m.z * scIn.r));
        float3 sc709;
        sc709.r = mad(-0.4986107647f, scXyz.z, mad(-1.53738296f, scXyz.y, 3.240969419f * scXyz.x));
        sc709.g = mad(0.04155509919f, scXyz.z, mad(1.87596786f, scXyz.y, -0.9692438841f * scXyz.x));
        sc709.b = mad(1.056971312f, scXyz.z, mad(-0.2039768398f, scXyz.y, 0.0556300208f * scXyz.x));
        outRgb = sc709 * rcp(min(80.0f, scTail.z));
    }
    else if (outMode == 1u)
    {
        float2 p = asfloat(cb0.Load2(min(cb0Base + 80u, RAW_MAX_OFFSET)));
        float3 sat = saturate(outRgb);
        outRgb = float3(
            apply_srgb_piecewise(sat.r, p.x, p.y),
            apply_srgb_piecewise(sat.g, p.x, p.y),
            apply_srgb_piecewise(sat.b, p.x, p.y)
        );
    }
    else if (outMode == 0u)
    {
        float gamma = asfloat(cb0.Load(min(cb0Base + 80u, RAW_MAX_OFFSET)));
        outRgb = pow(saturate(outRgb), rcp(max(gamma, 1e-6f)));
    }

    // Optional blue-noise dithering (cb2 at tabA + 0x80, noise texture at tabA + 0x20).
    uint cb2Base;
    ByteAddressBuffer cb2 = open_cbv(tabA, 128u, cb2Base);
    const uint4 ditherCfg = cb2.Load4(min(cb2Base + 32u, RAW_MAX_OFFSET));
    [branch]
    if (ditherCfg.x != 0u)
    {
        const uint frameIdx = cb2.Load(min(cb2Base + 92u, RAW_MAX_OFFSET));
        const uint ix = uint(inp.svPos.x) & 63u;
        const uint iy = uint(inp.svPos.y) & 63u;
        const uint layer = (ditherCfg.y != 0u) ? (frameIdx & 31u) : 31u;
        Texture2DArray<float4> noiseTex = ResourceDescriptorHeap[view_slot(tabA, 32u)];
        float n = mad(noiseTex.Load(int4(ix, iy, layer, 0)).x, 2.0f, -1.0f);
        if (ditherCfg.z != 0u)
        {
            n = (1.0f - sqrt(max(0.0f, 1.0f - abs(n)))) * sign(n);
        }
        outRgb = mad(asfloat(ditherCfg.w), n, outRgb);
    }

    return float4(outRgb, src.a);
}
