# GPU Debugging & Profiling Tools

How to point each graphics tool at larp. larp's host renderer is D3D12 only; under Wine/Proton the D3D12 calls become Vulkan inside vkd3d-proton, outside larp. Every switch below is an environment variable, set before `larp.exe` starts ([reference](environment-variables.md#mods-amd-workarounds-performance--diagnostics)).

**Readable captures:** set `LARP_GPU_MARKERS=1` for any of these tools. The host's command lists then carry named ranges wherever the work changes kind (a new set of render targets, another compute program, the layer's own uploads and copies, the present's copy) or the title enters its next render phase. Without it, a capture is a flat list of thousands of calls.

| Tool | Install | Use with larp |
|---|---|---|
| **PIX** | `winget install Microsoft.PIX` | `LARP_PIX=1` (also turns markers on), start larp, then in PIX use *Attach* to `larp.exe` and take a GPU or timing capture. Pipelines are cached separately with and without PIX loaded, so the first run with it compiles again. |
| **D3D12 debug layer** | Windows *Settings → System → Optional features → Graphics Tools* | `LARP_D3D12_DEBUG=1`; add `LARP_D3D12_GBV=1` for GPU-based validation (very slow). Messages go to the log and into the failure text on a device removal. |
| **DRED** | built into Windows | `LARP_D3D12_DRED=1`: on a device removal the log names the command each list stopped at and the faulting address; with markers, the range it was in. |
| **Nsight Graphics** | [developer.nvidia.com/nsight-graphics](https://developer.nvidia.com/nsight-graphics) | Launch `larp.exe` from Nsight Graphics (*Graphics Capture* or *GPU Trace*) with `LARP_GPU_MARKERS=1` in its environment. Object names: `LARP_NAME_OBJECTS=1`. |
| **Nsight Systems** | [developer.nvidia.com/nsight-systems](https://developer.nvidia.com/nsight-systems) | `nsys profile --trace=dx12-annotations,wddm -o larp larp.exe` with `LARP_GPU_MARKERS=1` (`dx12-annotations` traces D3D12 and its named ranges). larp's threads carry their names (Windows thread descriptions). With Reflex on, Nsight Systems' Reflex row shows the latency markers, input sample included. |
| **Nsight Aftermath** | SDK zip from [developer.nvidia.com/nsight-aftermath](https://developer.nvidia.com/nsight-aftermath) | Build with `cargo build --release -p larp --features aftermath`; run with `LARP_AFTERMATH=<dump folder>` and `LARP_AFTERMATH_PATH=<SDK>\lib\x64` (or copy `GFSDK_Aftermath_Lib.x64.dll` beside `larp.exe`). Open the `.nv-gpudmp` in Nsight Graphics. Off under Wine. |
| **Streamline (DLSS, Reflex, PCL)** | release zip from [github.com/NVIDIA-RTX/Streamline](https://github.com/NVIDIA-RTX/Streamline/releases) | Copy the SDK's `bin\x64` DLLs into `<larp>\streamline\`, or set `LARP_STREAMLINE_DIR=<SDK>\bin\x64`; `LARP_FG_BACKEND=streamline` selects it. Reflex goes through Streamline's PCL when Streamline is active, NVAPI otherwise (`LARP_REFLEX`, or the F10 menu). The standalone Reflex SDK is not needed. |
| **RenderDoc** | `winget install BaldurKarlsson.RenderDoc` | Launch `larp.exe` from RenderDoc with `LARP_GPU_MARKERS=1`. |
| **Vulkan SDK** | `winget install KhronosGroup.VulkanSDK` | larp makes no Vulkan calls. Under Wine/Proton the validation layer checks vkd3d-proton's output: `VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation`, with `VKD3D_CONFIG` / `VKD3D_DEBUG` for vkd3d-proton's own checks. |

## What the markers cost

One `BeginEvent`/`EndEvent` pair per range: a few hundred per frame. That is small, but off by default; the D3D12 runtime passes them to whichever tool is attached, and drops them when none is.
