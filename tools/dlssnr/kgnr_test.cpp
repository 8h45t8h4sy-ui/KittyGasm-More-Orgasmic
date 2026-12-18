// Smoke test for kgnr.dll outside the game: a D3D12 device and queue, a float colour frame, zero motion and a
// flat depth, handed over at queue level as larp does; prints the status and how much the network changed the frame.
#include <windows.h>
#include <d3d12.h>
#include <dxgi1_4.h>
#include <cmath>
#include <cstdio>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <vector>
#pragma comment(lib, "d3d12.lib")
#pragma comment(lib, "dxgi.lib")

struct KgnrFrame {
    uint32_t size; ID3D12Device* device; ID3D12CommandQueue* queue;
    ID3D12Resource* colour; uint32_t colour_state; ID3D12Resource* motion; uint32_t motion_state;
    ID3D12Resource* depth; uint32_t depth_state; uint32_t depth_inverted;
    float motion_scale_x, motion_scale_y; uint32_t reset; uint32_t linear_hdr;
};

static const UINT W = 1968, H = 1104;
static ID3D12Device* dev; static ID3D12CommandQueue* q; static ID3D12Fence* fence; static UINT64 fv;
static ID3D12CommandAllocator* alloc; static ID3D12GraphicsCommandList* cl;

static void wait_idle() { q->Signal(fence, ++fv); HANDLE e = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    fence->SetEventOnCompletion(fv, e); WaitForSingleObject(e, INFINITE); CloseHandle(e); }
static ID3D12Resource* tex(DXGI_FORMAT f) {
    D3D12_HEAP_PROPERTIES hp{D3D12_HEAP_TYPE_DEFAULT}; D3D12_RESOURCE_DESC d{};
    d.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D; d.Width = W; d.Height = H; d.DepthOrArraySize = 1; d.MipLevels = 1;
    d.Format = f; d.SampleDesc.Count = 1; d.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    ID3D12Resource* r = nullptr;
    if (FAILED(dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &d, D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(&r)))) { std::printf("texture failed\n"); std::exit(1); }
    return r;
}
static ID3D12Resource* buf(UINT64 n, D3D12_HEAP_TYPE t) {
    D3D12_HEAP_PROPERTIES hp{t}; D3D12_RESOURCE_DESC d{}; d.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER; d.Width = n;
    d.Height = 1; d.DepthOrArraySize = 1; d.MipLevels = 1; d.SampleDesc.Count = 1; d.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    ID3D12Resource* r = nullptr;
    dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &d, t == D3D12_HEAP_TYPE_UPLOAD ? D3D12_RESOURCE_STATE_GENERIC_READ : D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&r));
    return r;
}
static void barrier(ID3D12Resource* r, D3D12_RESOURCE_STATES a, D3D12_RESOURCE_STATES b) {
    D3D12_RESOURCE_BARRIER x{}; x.Transition.pResource = r; x.Transition.StateBefore = a; x.Transition.StateAfter = b;
    x.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES; cl->ResourceBarrier(1, &x);
}
static void copy(ID3D12Resource* t, ID3D12Resource* b, bool to_texture, DXGI_FORMAT f) {
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT fp{}; D3D12_RESOURCE_DESC d = t->GetDesc();
    dev->GetCopyableFootprints(&d, 0, 1, 0, &fp, nullptr, nullptr, nullptr);
    D3D12_TEXTURE_COPY_LOCATION tl{t, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX}; tl.SubresourceIndex = 0;
    D3D12_TEXTURE_COPY_LOCATION bl{b, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT}; bl.PlacedFootprint = fp; (void)f;
    if (to_texture) cl->CopyTextureRegion(&tl, 0, 0, 0, &bl, nullptr); else cl->CopyTextureRegion(&bl, 0, 0, 0, &tl, nullptr);
}
static uint16_t half(float v) {   // positive normal values only
    uint32_t x; std::memcpy(&x, &v, 4); int e = int((x >> 23) & 255) - 127 + 15; if (v <= 0 || e <= 0) return 0;
    return uint16_t((e << 10) | ((x >> 13) & 1023));
}
static float unhalf(uint16_t h) { int e = (h >> 10) & 31; if (!e) return 0; uint32_t x = uint32_t(e - 15 + 127) << 23 | uint32_t(h & 1023) << 13; float f; std::memcpy(&f, &x, 4); return f; }

int main(int argc, char** argv) {
    if (argc < 2) { std::printf("usage: kgnr_test <kgnr.dll> [frames]\n"); return 2; }
    const int frames = argc > 2 ? std::atoi(argv[2]) : 400;
    HMODULE m = LoadLibraryExA(argv[1], nullptr, LOAD_WITH_ALTERED_SEARCH_PATH);
    if (!m) { std::printf("load failed %lu\n", GetLastError()); return 1; }
    auto open = (int (*)())GetProcAddress(m, "kgnr_open");
    auto run = (int (*)(const KgnrFrame*))GetProcAddress(m, "kgnr_run");
    auto status = (int (*)(char*, int))GetProcAddress(m, "kgnr_status");
    std::printf("kgnr_open: %d\n", open());
    if (FAILED(D3D12CreateDevice(nullptr, D3D_FEATURE_LEVEL_12_0, IID_PPV_ARGS(&dev)))) { std::printf("no device\n"); return 1; }
    D3D12_COMMAND_QUEUE_DESC qd{D3D12_COMMAND_LIST_TYPE_DIRECT}; dev->CreateCommandQueue(&qd, IID_PPV_ARGS(&q));
    dev->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence));
    dev->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&alloc));
    dev->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc, nullptr, IID_PPV_ARGS(&cl));
    ID3D12Resource* colour = tex(DXGI_FORMAT_R16G16B16A16_FLOAT), *motion = tex(DXGI_FORMAT_R16G16_FLOAT), *depth = tex(DXGI_FORMAT_R32_FLOAT);
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT fp{}; UINT64 total = 0; D3D12_RESOURCE_DESC cd = colour->GetDesc();
    dev->GetCopyableFootprints(&cd, 0, 1, 0, &fp, nullptr, nullptr, &total);
    ID3D12Resource* up = buf(total, D3D12_HEAP_TYPE_UPLOAD), *back = buf(total, D3D12_HEAP_TYPE_READBACK);
    uint8_t* p = nullptr; up->Map(0, nullptr, (void**)&p);
    std::vector<uint16_t> src(size_t(W) * H * 4);
    for (UINT y = 0; y < H; ++y) for (UINT x = 0; x < W; ++x) {   // a lit scene-like pattern: soft bands and a checker
        float b = 0.15f + 0.6f * float(y) / H, c = ((x / 48 + y / 48) & 1) ? 1.0f : 0.55f;
        float r = b * c * (0.8f + 0.2f * std::sin(x * 0.01f)), g = b * c * 0.9f, bl = b * c * (0.7f + 0.3f * std::cos(y * 0.013f));
        uint16_t* px = &src[(size_t(y) * W + x) * 4]; px[0] = half(r); px[1] = half(g); px[2] = half(bl); px[3] = half(1.0f);
        std::memcpy(p + fp.Offset + size_t(y) * fp.Footprint.RowPitch + x * 8, px, 8);
    }
    up->Unmap(0, nullptr);
    barrier(colour, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST); copy(colour, up, true, DXGI_FORMAT_R16G16B16A16_FLOAT);
    barrier(colour, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    D3D12_DISCARD_REGION none{}; (void)none;
    cl->Close(); ID3D12CommandList* l = cl; q->ExecuteCommandLists(1, &l); wait_idle();
    // motion and depth stay as created (zeroed memory on a fresh committed resource): no motion, depth 0
    KgnrFrame f{sizeof(KgnrFrame), dev, q, colour, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, motion,
                D3D12_RESOURCE_STATE_COMMON, depth, D3D12_RESOURCE_STATE_COMMON, 1, 1.0f, 1.0f, 1, 1};
    int ran = 0, first = -1; char s[512];
    DWORD t0 = GetTickCount();
    for (int i = 0; i < frames; ++i) {
        // reset the colour each frame (the network runs in place), as a game renders a new frame
        alloc->Reset(); cl->Reset(alloc, nullptr);
        barrier(colour, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST); copy(colour, up, true, DXGI_FORMAT_R16G16B16A16_FLOAT);
        barrier(colour, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        cl->Close(); q->ExecuteCommandLists(1, &l);
        f.reset = i == 0;
        const int r = run(&f);
        if (r && first < 0) { first = i; std::printf("first frame run at %d (%.1f s)\n", i, (GetTickCount() - t0) / 1000.0); }
        ran += r; wait_idle();
        if (!r && first < 0) Sleep(50);
        if (first >= 0 && i - first >= 120) break;
    }
    status(s, sizeof s); std::printf("status: %s\nframes run: %d\n", s, ran);
    alloc->Reset(); cl->Reset(alloc, nullptr);
    barrier(colour, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE);
    copy(colour, back, false, DXGI_FORMAT_R16G16B16A16_FLOAT); cl->Close(); q->ExecuteCommandLists(1, &l); wait_idle();
    back->Map(0, nullptr, (void**)&p); double sum = 0, mx = 0; size_t changed = 0;
    for (UINT y = 0; y < H; ++y) for (UINT x = 0; x < W; ++x) for (int c = 0; c < 3; ++c) {
        float a = unhalf(src[(size_t(y) * W + x) * 4 + c]); uint16_t hb; std::memcpy(&hb, p + fp.Offset + size_t(y) * fp.Footprint.RowPitch + x * 8 + c * 2, 2);
        double d = std::fabs(double(unhalf(hb)) - a); sum += d; mx = d > mx ? d : mx; changed += d > 1e-3;
    }
    std::printf("output vs input: mean |diff| %.5f, max %.4f, %.1f%% of values changed\n", sum / (double(W) * H * 3), mx, 100.0 * changed / (double(W) * H * 3));
    return ran > 0 ? 0 : 3;
}
