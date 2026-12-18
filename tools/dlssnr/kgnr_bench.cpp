// Times kgnr.dll's hand-over outside the game at 2560x1440: the D3D12 queue's GPU span around the network
// (copy in, the wait on the Vulkan device, the network, the copy out), the CPU time of kgnr_run, and the
// Vulkan side's own GPU time. Serial (idle between frames) and back to back (as a game submits).
#include <windows.h>
#include <d3d12.h>
#include <dxgi1_4.h>
#include <algorithm>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <vector>
#pragma comment(lib, "d3d12.lib")
#pragma comment(lib, "dxgi.lib")

struct KgnrFrame {
    uint32_t size; ID3D12Device* device; ID3D12CommandQueue* queue;
    ID3D12Resource* colour; uint32_t colour_state; ID3D12Resource* motion; uint32_t motion_state;
    ID3D12Resource* depth; uint32_t depth_state; uint32_t depth_inverted;
    float motion_scale_x, motion_scale_y; uint32_t reset; uint32_t linear_hdr;
};

static const UINT W = 2560, H = 1440;
static ID3D12Device* dev; static ID3D12CommandQueue* q; static ID3D12Fence* fence; static UINT64 fv;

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
static double ms_since(LARGE_INTEGER a) { LARGE_INTEGER b, f; QueryPerformanceCounter(&b); QueryPerformanceFrequency(&f);
    return double(b.QuadPart - a.QuadPart) * 1000.0 / double(f.QuadPart); }
static void stats(const char* what, std::vector<double> v) {
    if (v.empty()) { std::printf("%-44s (none)\n", what); return; }
    std::sort(v.begin(), v.end()); double s = 0; for (double x : v) s += x;
    std::printf("%-44s mean %6.3f  median %6.3f  p95 %6.3f  max %6.3f ms\n", what, s / v.size(), v[v.size() / 2],
                v[size_t(v.size() * 0.95)], v.back());
}

int main(int argc, char** argv) {
    if (argc < 2) { std::printf("usage: kgnr_bench <kgnr.dll> [frames]\n"); return 2; }
    const int frames = argc > 2 ? std::atoi(argv[2]) : 300;
    HMODULE m = LoadLibraryExA(argv[1], nullptr, LOAD_WITH_ALTERED_SEARCH_PATH);
    if (!m) { std::printf("load failed %lu\n", GetLastError()); return 1; }
    auto open = (int (*)())GetProcAddress(m, "kgnr_open");
    auto run = (int (*)(const KgnrFrame*))GetProcAddress(m, "kgnr_run");
    auto status = (int (*)(char*, int))GetProcAddress(m, "kgnr_status");
    auto gpu = (void (*)(float*, float*))GetProcAddress(m, "kgnr_gpu_ms");
    if (!open || !run || !status || !gpu) { std::printf("missing exports\n"); return 1; }
    std::printf("kgnr_open: %d\n", open());
    if (FAILED(D3D12CreateDevice(nullptr, D3D_FEATURE_LEVEL_12_0, IID_PPV_ARGS(&dev)))) { std::printf("no device\n"); return 1; }
    D3D12_COMMAND_QUEUE_DESC qd{D3D12_COMMAND_LIST_TYPE_DIRECT}; dev->CreateCommandQueue(&qd, IID_PPV_ARGS(&q));
    dev->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence));
    UINT64 freq = 0; q->GetTimestampFrequency(&freq);

    // A ring of lists: before (timestamp 0) and after (timestamp 1, resolve) each frame.
    const int R = 8;
    ID3D12CommandAllocator* alloc[R]; ID3D12GraphicsCommandList* before[R]; ID3D12GraphicsCommandList* after[R];
    UINT64 slot_done[R] = {};
    for (int i = 0; i < R; ++i) {
        dev->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&alloc[i]));
        dev->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc[i], nullptr, IID_PPV_ARGS(&before[i])); before[i]->Close();
        dev->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc[i], nullptr, IID_PPV_ARGS(&after[i])); after[i]->Close();
    }
    D3D12_QUERY_HEAP_DESC qh{D3D12_QUERY_HEAP_TYPE_TIMESTAMP, UINT(2 * R)}; ID3D12QueryHeap* heap; dev->CreateQueryHeap(&qh, IID_PPV_ARGS(&heap));
    D3D12_HEAP_PROPERTIES rb{D3D12_HEAP_TYPE_READBACK}; D3D12_RESOURCE_DESC bd{}; bd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    bd.Width = 16 * R; bd.Height = 1; bd.DepthOrArraySize = 1; bd.MipLevels = 1; bd.SampleDesc.Count = 1; bd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    ID3D12Resource* stamps; dev->CreateCommittedResource(&rb, D3D12_HEAP_FLAG_NONE, &bd, D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&stamps));

    ID3D12Resource* colour = tex(DXGI_FORMAT_R16G16B16A16_FLOAT), *motion = tex(DXGI_FORMAT_R16G16_FLOAT), *depth = tex(DXGI_FORMAT_R32_FLOAT);
    KgnrFrame f{sizeof(KgnrFrame), dev, q, colour, D3D12_RESOURCE_STATE_COMMON, motion, D3D12_RESOURCE_STATE_COMMON,
                depth, D3D12_RESOURCE_STATE_COMMON, 1, 1.0f / W, 1.0f / H, 1, 1};

    // Until the network is built.
    int i = 0;
    for (; i < 2000; ++i) { f.reset = i == 0; if (run(&f)) break; wait_idle(); Sleep(50); }
    wait_idle();
    std::printf("network ready after %d frames\n", i);
    f.reset = 0;

    auto frame = [&](int n, bool serial, std::vector<double>& span, std::vector<double>& cpu, bool time_gpu) {
        const int s = n % R;
        if (slot_done[s] && fence->GetCompletedValue() < slot_done[s]) {   // the slot's lists are still on the GPU
            HANDLE e = CreateEventW(nullptr, FALSE, FALSE, nullptr); fence->SetEventOnCompletion(slot_done[s], e);
            WaitForSingleObject(e, INFINITE); CloseHandle(e);
        }
        if (time_gpu && slot_done[s]) {
            UINT64* p = nullptr; D3D12_RANGE r{size_t(16 * s), size_t(16 * s + 16)}; stamps->Map(0, &r, (void**)&p);
            const UINT64 a = p[2 * s], b = p[2 * s + 1]; stamps->Unmap(0, nullptr);
            if (b > a) span.push_back(double(b - a) * 1000.0 / double(freq));
        }
        alloc[s]->Reset();
        before[s]->Reset(alloc[s], nullptr); before[s]->EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * s); before[s]->Close();
        after[s]->Reset(alloc[s], nullptr); after[s]->EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * s + 1);
        after[s]->ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * s, 2, stamps, 16 * s); after[s]->Close();
        ID3D12CommandList* l = before[s]; q->ExecuteCommandLists(1, &l);
        LARGE_INTEGER t0; QueryPerformanceCounter(&t0);
        run(&f);
        cpu.push_back(ms_since(t0));
        l = after[s]; q->ExecuteCommandLists(1, &l);
        q->Signal(fence, ++fv); slot_done[s] = fv;
        if (serial) wait_idle();
    };

    std::vector<double> span, cpu, none;
    for (int n = 0; n < 60; ++n) frame(n, true, none, none, false);   // settle
    for (int n = 0; n < frames + R; ++n) frame(n, true, n >= R ? span : none, cpu, n >= R);
    float total = 0, model = 0; gpu(&total, &model);
    std::printf("\n== one frame at a time (queue idle between) ==\n");
    stats("D3D12 queue span around the network", span);
    stats("kgnr_run on the CPU", cpu);
    std::printf("%-44s %6.3f ms (model %.3f)\n", "Vulkan side's own GPU time (average)", total, model);

    span.clear(); cpu.clear();
    std::fill(std::begin(slot_done), std::end(slot_done), 0);
    LARGE_INTEGER t0; QueryPerformanceCounter(&t0);
    for (int n = 0; n < frames + R; ++n) frame(n, false, n >= R ? span : none, cpu, n >= R);
    wait_idle();
    const double wall = ms_since(t0) / (frames + R);
    gpu(&total, &model);
    std::printf("\n== back to back (as a game submits) ==\n");
    stats("D3D12 queue span around the network", span);
    stats("kgnr_run on the CPU", cpu);
    std::printf("%-44s %6.3f ms\n", "wall time a frame", wall);
    std::printf("%-44s %6.3f ms (model %.3f)\n", "Vulkan side's own GPU time (average)", total, model);
    char st[512]; status(st, sizeof st); std::printf("\nstatus: %s\n", st);
    return 0;
}
