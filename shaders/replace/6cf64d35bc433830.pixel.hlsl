// 6cf64d35bc433830, pixel: PS_BlitUISDRToBackbuffer_8e9c2e8a_Wrapped (HDR UI composite).
// Lockstep companion to 76cf21306691cd0c (PS_BlitHDRACES): keeps HUD/menus at exact target
// UI paper white with true 0-nit black background when the native HDR fix is active.
//
// Interface (matches translation 1:1):
// - b0, space0: UserData (12 dwords): ud[2].x = slot 0 table (tabA)
// - t252, space1: descriptor table slot lists
// - s0, space0: immediate static sampler
// - ISG1: SV_Position0 (reg 0, xyzw, noperspective, xy used),
//         COLOR0 (reg 1, xyzw, linear),
//         TEXCOORD0 (reg 2, xy, linear, xy used)
// - OSG1: SV_Target0 (reg 0, xyzw)

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[3];
};

ByteAddressBuffer t_tables : register(t252, space1);
SamplerState s0 : register(s0, space0);

static const uint HDR_PARAMS_SLOT = HEAP_VIEW_SLOT + 3u;
static const uint RAW_MAX_OFFSET  = 2147483584u;
static const uint HDR_MAGIC       = 0x48445231u;

static const float3 AP1_LUMA = float3(0.2722287178f, 0.6740816832f, 0.05368952081f);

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

float srgb_to_linear_ch(float c)
{
    return (c > 0.04044999927f)
        ? pow(max((c + 0.0549999997f) * 0.9478673339f, 0.0f), 2.400000095f)
        : (c * 0.07739938051f);
}

float3 rec709_to_ap1(float3 lin709)
{
    // Rec.709 -> CIE XYZ (D65)
    float3 xyz65;
    xyz65.x = mad(0.1804808378f, lin709.b, mad(0.3575842977f, lin709.g, 0.4123908877f * lin709.r));
    xyz65.y = mad(0.07219233364f, lin709.b, mad(0.7151685953f, lin709.g, 0.2126390636f * lin709.r));
    xyz65.z = mad(0.9505323172f, lin709.b, mad(0.1191947237f, lin709.g, 0.01933082007f * lin709.r));

    // Bradford D65 -> D60
    float3 xyz60;
    xyz60.x = mad(-0.01497100014f, xyz65.z, mad(0.006105309818f, xyz65.y, 1.013030052f * xyz65.x));
    xyz60.y = mad(-0.005032029934f, xyz65.z, mad(0.9981650114f, xyz65.y, 0.00769822998f * xyz65.x));
    xyz60.z = mad(0.9245070219f, xyz65.z, mad(0.004685159773f, xyz65.y, -0.00284131011f * xyz65.x));

    // XYZ (D60) -> ACES AP0
    float3 ap0;
    ap0.r = mad(-9.747999866e-05f, xyz60.z, 1.049811006f * xyz60.x);
    ap0.g = mad(0.09824003279f, xyz60.z, mad(1.37331295f, xyz60.y, -0.4959029555f * xyz60.x));
    ap0.b = mad(0.9912521243f, xyz60.z, 3.999999976e-08f * xyz60.x);

    // ACES AP0 -> ACES AP1
    float3 ap1;
    ap1.r = mad(-0.2149285525f, ap0.b, mad(-0.2365108132f, ap0.g, 1.4514395f * ap0.r));
    ap1.g = mad(-0.09967593849f, ap0.b, mad(1.176230073f, ap0.g, -0.07655388117f * ap0.r));
    ap1.b = mad(0.997716248f, ap0.b, mad(-0.006032450125f, ap0.g, 0.008316130377f * ap0.r));
    return ap1;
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

    // Sample SDR UI texture (tabA + 0x20).
    Texture2D<float4> uiTex = ResourceDescriptorHeap[view_slot(tabA, 32u)];
    float4 src = uiTex.SampleLevel(s0, inp.uv, 0.0f);

    // Open UI/dither CBV cb2 (tabA + 0x60).
    uint cb2Base;
    ByteAddressBuffer cb2 = open_cbv(tabA, 96u, cb2Base);
    const uint2 uiCfg = cb2.Load2(min(cb2Base + 48u, RAW_MAX_OFFSET));
    const float alphaGamma = asfloat(uiCfg.x); // +0x30
    const uint  isSrgb     = uiCfg.y;          // +0x34

    // Decode SDR UI to linear Rec.709, then convert to linear ACES AP1.
    float3 lin709;
    [branch]
    if (isSrgb != 0u)
    {
        lin709 = float3(
            srgb_to_linear_ch(src.r),
            srgb_to_linear_ch(src.g),
            srgb_to_linear_ch(src.b)
        );
    }
    else
    {
        lin709 = pow(max(src.rgb, 0.0f), 2.200000048f);
    }

    float3 ap1 = rec709_to_ap1(lin709);

    // Read live calibration parameters from reserved view-heap slot HEAP_VIEW_SLOT + 3.
    ByteAddressBuffer hdrBuf = ResourceDescriptorHeap[HDR_PARAMS_SLOT];
    const uint4 hdr0 = hdrBuf.Load4(0u);
    const bool fixActive = (hdr0.x == HDR_MAGIC) && ((hdr0.y & 1u) != 0u);

    float3 outAp1;
    [branch]
    if (fixActive)
    {
        const float paperWhite = max(asfloat(hdr0.w), 80.0f);
        const float uiWhite    = max(asfloat(hdrBuf.Load(16u)), 80.0f);
        const float sceneGain  = max(paperWhite / 350.0f, 1e-4f);

        // Lockstep with PS_BlitHDRACES: pre-divide by sceneGain so UI lands at exact uiWhite nits
        // with zero black_pt offset and exact linear-space alpha blending over the 3D HDR scene.
        outAp1 = max(ap1, 0.0f) * (uiWhite / sceneGain);
    }
    else
    {
        // Vanilla title path: pre-invert PS_BlitHDRACES's contrast*(gain*rgb - black_pt) + black_pt.
        uint cb1Base;
        ByteAddressBuffer cb1 = open_cbv(tabA, 64u, cb1Base);
        const float uiHigh    = asfloat(cb1.Load(min(cb1Base + 80u, RAW_MAX_OFFSET)));  // +0x50
        const float2 uiLowKn  = asfloat(cb1.Load2(min(cb1Base + 104u, RAW_MAX_OFFSET))); // +0x68, +0x6c
        const float blackPt   = asfloat(cb1.Load(min(cb1Base + 120u, RAW_MAX_OFFSET))); // +0x78
        const float gain      = asfloat(cb1.Load(min(cb1Base + 140u, RAW_MAX_OFFSET))); // +0x8c
        const float contrast  = asfloat(cb1.Load(min(cb1Base + 148u, RAW_MAX_OFFSET))); // +0x94

        float luma = dot(ap1, AP1_LUMA);
        float t = saturate((luma - uiLowKn.y) * rcp(1.0f - uiLowKn.y));
        float smooth = t * t * mad(-2.0f, t, 3.0f);
        float uiScale = mad(uiHigh - uiLowKn.x, smooth, uiLowKn.x);
        float targetY = uiScale * luma;
        float preY = mad(targetY - blackPt, rcp(max(1e-6f, contrast)), blackPt);
        float scale = preY * rcp(max(1e-6f, luma) * max(1e-6f, gain));
        outAp1 = ap1 * scale;
    }

    // Optional blue-noise dithering (cb2 + 0x20, noise array at tabA + 0x00).
    const uint4 ditherCfg = cb2.Load4(min(cb2Base + 32u, RAW_MAX_OFFSET));
    [branch]
    if (ditherCfg.x != 0u)
    {
        const uint frameIdx = cb2.Load(min(cb2Base + 92u, RAW_MAX_OFFSET));
        const uint ix = uint(inp.svPos.x) & 63u;
        const uint iy = uint(inp.svPos.y) & 63u;
        const uint layer = (ditherCfg.y != 0u) ? (frameIdx & 31u) : 31u;
        Texture2DArray<float4> noiseTex = ResourceDescriptorHeap[view_slot(tabA, 0u)];
        float n = mad(noiseTex.Load(int4(ix, iy, layer, 0)).x, 2.0f, -1.0f);
        if (ditherCfg.z != 0u)
        {
            n = (1.0f - sqrt(max(0.0f, 1.0f - abs(n)))) * sign(n);
        }
        outAp1 = mad(asfloat(ditherCfg.w), n, outAp1);
    }

    float outAlpha = pow(max(src.a, 0.0f), alphaGamma);
    return float4(outAp1, outAlpha);
}
