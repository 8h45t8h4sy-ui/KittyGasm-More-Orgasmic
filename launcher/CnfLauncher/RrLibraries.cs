using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Net.Http;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;

namespace CnfLauncher;

/// <summary>
/// On-demand setup helpers for both Ray Reconstruction / Ray Regeneration backends:
/// 1. AMD FidelityFX Ray Regeneration (`amd_fidelityfx_denoiser_dx12.dll`, MIT FidelityFX SDK v2.4.0 -> `bin\fsr\`)
/// 2. WrongGPU DLSS-RR Preset F (`WrongGPU-0.6.5.zip`, MIT -> `bin\wronggpu\wronggpu_runtime.dll`, plus headless
///    conversion of `nvngx_dlssd.dll` v310.7+ from a local game or NVIDIA's public DLSS SDK -> `bin\wronggpu\model.wgcm`).
/// Zero NVIDIA binaries are shipped with CNF-KittyGasm.
/// </summary>
internal static class RrLibraries
{
    private const string FfxBaseUrl =
        "https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/raw/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/signedbin";

    private static readonly (string Name, string Sha256, long Size)[] DenoiserFiles =
    {
        ("amd_fidelityfx_denoiser_dx12.dll", "4ca5182d5c8a855441e0c82673716e4776f9afcfadfdb4225d2fc6113b0f853c", 8_993_552),
    };

    /// <summary>Official NVIDIA DLSS 310.9.16 SDK Ray Reconstruction DLL (x86_64 release, git blob SHA-1 verified).</summary>
    internal const string DlssdBaseUrl =
        "https://github.com/NVIDIA/DLSS/raw/v310.9.16/lib/Windows_x86_64/rel";
    internal const string DlssdFileName = "nvngx_dlssd.dll";
    private const string DlssdGitBlob = "36efb7890a7f5754935647c6b3510e21a096512f";
    private const long DlssdSize = 48_343_664;

    /// <summary>Official NVIDIA DLSS 310.9.16 SDK base URL (Super Resolution Model M + DLSS-G FG Lite).</summary>
    internal const string Dlss310916BaseUrl =
        "https://github.com/NVIDIA/DLSS/raw/v310.9.16/lib/Windows_x86_64/rel";

    /// <summary>Official NVIDIA DLSS 310.9.16 SDK Super Resolution DLL (Model M, x86_64 release, git blob SHA-1 verified).</summary>
    internal const string DlssSrFileName = "nvngx_dlss.dll";
    private const string DlssSrGitBlob = "23c4672e4a31ef303e8f98ff4f0d146bd1718ccf";
    private const long DlssSrSize = 58_956_912;

    internal const string WrongGpuReleaseUrl =
        "https://github.com/phantoslayer21/wronggpu/releases/download/v0.6.5/WrongGPU-0.6.5.zip";
    internal const string WrongGpuZipSha256 =
        "49187187832a2dd84b87e429b24f4952d57ad70c1847970c202be3e5a32e04fc";

    internal static string FsrDenoiserDll(string cnfRoot)
        => Path.Combine(FsrLibraries.Folder(cnfRoot), "amd_fidelityfx_denoiser_dx12.dll");

    internal static string DlssdPath(string cnfRoot)
        => Path.Combine(cnfRoot, "nvidia-dlss", DlssdFileName);

    /// <summary>True when `nvidia-dlss\nvngx_dlssd.dll` exists and matches a verified Preset F build (310.9.16 or 310.9.1).</summary>
    internal static bool HasVerifiedDlssd(string cnfRoot)
    {
        var path = DlssdPath(cnfRoot);
        if (!File.Exists(path)) return false;
        try
        {
            var info = new FileInfo(path);
            if (info.Length != DlssdSize) return false;
            var actual = Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(path)));
            return actual.Equals("b49435ae346f227feafe7bbe937d88277ea0ee7323975ec06488f377fdb46cee", StringComparison.OrdinalIgnoreCase)
                || actual.Equals("4bc7ea5fcb2f32cf86bc2cb072e8d2860914a0be511cbdcb2fc206c1d9d83b80", StringComparison.OrdinalIgnoreCase);
        }
        catch (IOException) { return false; }
    }

    internal static string DlssSrPath(string cnfRoot)
        => Path.Combine(cnfRoot, "nvidia-dlss", DlssSrFileName);

    internal static string WrongGpuModelMDir(string cnfRoot)
        => Path.Combine(WrongGpuFolder(cnfRoot), "model-m");

    internal static string WrongGpuModelMFile(string cnfRoot)
        => Path.Combine(WrongGpuModelMDir(cnfRoot), "model.wgcm");

    internal static string SharedWrongGpuModelMFile()
    {
        var appData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        if (string.IsNullOrEmpty(appData)) return "";
        var root = Path.Combine(appData, "WrongGPU", "model", "model.wgcm");
        if (File.Exists(root)) return root;
        return Path.Combine(appData, "WrongGPU", "model", "M", "model.wgcm");
    }

    internal static bool HasWrongGpuModelM(string cnfRoot)
    {
        var local = WrongGpuModelMFile(cnfRoot);
        if (File.Exists(local) && new FileInfo(local).Length > 0) return true;
        var shared = SharedWrongGpuModelMFile();
        return !string.IsNullOrEmpty(shared) && File.Exists(shared) && new FileInfo(shared).Length > 0;
    }

    internal static bool HasWrongGpuSrReady(string cnfRoot)
        => HasWrongGpuRuntime(cnfRoot) && HasWrongGpuModelM(cnfRoot);

    internal static string? FindGameDlssSrDll()
    {
        var suffixes = new[]
        {
            @"Program Files (x86)\Steam\steamapps\common\War Thunder\win64\nvngx_dlss.dll",
            @"SteamLibrary\steamapps\common\War Thunder\win64\nvngx_dlss.dll",
            @"Steam\steamapps\common\War Thunder\win64\nvngx_dlss.dll",
            @"Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077\bin\x64\nvngx_dlss.dll",
            @"SteamLibrary\steamapps\common\Cyberpunk 2077\bin\x64\nvngx_dlss.dll",
            @"Program Files (x86)\Steam\steamapps\common\PortalRTX\bin\nvngx_dlss.dll",
            @"SteamLibrary\steamapps\common\PortalRTX\bin\nvngx_dlss.dll",
        };
        foreach (var drive in DriveInfo.GetDrives())
        {
            if (!drive.IsReady || drive.DriveType != DriveType.Fixed) continue;
            foreach (var rel in suffixes)
            {
                var candidate = Path.Combine(drive.RootDirectory.FullName, rel);
                if (File.Exists(candidate)) return candidate;
            }
        }
        return null;
    }

    internal static async Task<string> DownloadDlssSrAsync(string cnfRoot, IProgress<int> percent, CancellationToken ct = default)
    {
        var dir = Path.Combine(cnfRoot, "nvidia-dlss");
        var files = new[] { (DlssSrFileName, DlssSrGitBlob, DlssSrSize) };
        await VerifiedDownload.FetchAsync(Dlss310916BaseUrl, files, dir, percent, ct, gitBlob: true);
        return DlssSrPath(cnfRoot);
    }

    internal static async Task<(bool Ok, string Output)> ConvertDlssSrModelMAsync(
        string cnfRoot, string dllPath, CancellationToken ct = default)
    {
        var exe = WrongGpuExe(cnfRoot);
        if (exe == null || !File.Exists(exe))
            return (false, "WrongGPU executable not installed in bin\\wronggpu\\ — download WrongGPU first.");

        if (!File.Exists(WrongGpuRuntimeDll(cnfRoot)))
            ExtractRuntimeFromExe(exe, WrongGpuRuntimeDll(cnfRoot));

        var start = new ProcessStartInfo(exe)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            WorkingDirectory = Path.GetDirectoryName(exe)!,
        };
        start.ArgumentList.Add("model");
        start.ArgumentList.Add("convert");
        start.ArgumentList.Add($"--model={dllPath}");
        start.ArgumentList.Add("--preset=M");
        start.ArgumentList.Add("--noscan");

        using var p = Process.Start(start) ?? throw new InvalidOperationException("WrongGPU converter did not start.");
        var stdoutTask = p.StandardOutput.ReadToEndAsync(ct);
        var stderrTask = p.StandardError.ReadToEndAsync(ct);
        await p.WaitForExitAsync(ct);
        var combined = (await stdoutTask + "\n" + await stderrTask).Trim();

        if (p.ExitCode != 0)
            return (false, string.IsNullOrWhiteSpace(combined) ? $"WrongGPU exited with code {p.ExitCode}." : combined);

        var shared = SharedWrongGpuModelMFile();
        if (!string.IsNullOrEmpty(shared) && File.Exists(shared))
        {
            Directory.CreateDirectory(WrongGpuModelMDir(cnfRoot));
            File.Copy(shared, WrongGpuModelMFile(cnfRoot), overwrite: true);
        }

        return (HasWrongGpuModelM(cnfRoot), combined);
    }

    internal static string WrongGpuFolder(string cnfRoot)
        => Path.Combine(cnfRoot, "bin", "wronggpu");

    internal static string WrongGpuRuntimeDll(string cnfRoot)
        => Path.Combine(WrongGpuFolder(cnfRoot), "wronggpu_runtime.dll");

    internal static string WrongGpuModelFile(string cnfRoot)
        => Path.Combine(WrongGpuFolder(cnfRoot), "model.wgcm");

    internal static string? WrongGpuExe(string cnfRoot)
    {
        var dir = WrongGpuFolder(cnfRoot);
        if (!Directory.Exists(dir)) return null;
        return Directory.GetFiles(dir, "WrongGPU*.exe", SearchOption.AllDirectories).FirstOrDefault();
    }

    internal static string SharedWrongGpuModelFile()
    {
        var appData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        return string.IsNullOrEmpty(appData) ? "" : Path.Combine(appData, "WrongGPU", "model", "F", "model.wgcm");
    }

    internal static bool HasFsrDenoiser(string cnfRoot)
    {
        var path = FsrDenoiserDll(cnfRoot);
        return File.Exists(path) && new FileInfo(path).Length > 0;
    }

    internal static bool HasWrongGpuRuntime(string cnfRoot)
    {
        var local = WrongGpuRuntimeDll(cnfRoot);
        if (File.Exists(local) && new FileInfo(local).Length > 0) return true;
        var appData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        if (!string.IsNullOrEmpty(appData))
        {
            var globalDll = Path.Combine(appData, "WrongGPU", "wronggpu_runtime.dll");
            if (File.Exists(globalDll) && new FileInfo(globalDll).Length > 0) return true;
        }
        return false;
    }

    internal static bool HasWrongGpuModel(string cnfRoot)
    {
        var local = WrongGpuModelFile(cnfRoot);
        if (File.Exists(local) && new FileInfo(local).Length > 0) return true;
        var shared = SharedWrongGpuModelFile();
        if (!string.IsNullOrEmpty(shared) && File.Exists(shared) && new FileInfo(shared).Length > 0) return true;
        var appData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        if (!string.IsNullOrEmpty(appData))
        {
            var globalModel = Path.Combine(appData, "WrongGPU", "model.wgcm");
            if (File.Exists(globalModel) && new FileInfo(globalModel).Length > 0) return true;
        }
        return false;
    }

    internal static bool HasWrongGpuReady(string cnfRoot)
        => HasWrongGpuRuntime(cnfRoot) && HasWrongGpuModel(cnfRoot);

    /// <summary>Searches common Steam/game paths across fixed drives for nvngx_dlssd.dll (310.7+).</summary>
    internal static string? FindGameDlssdDll()
    {
        var suffixes = new[]
        {
            @"Program Files (x86)\Steam\steamapps\common\War Thunder\win64\nvngx_dlssd.dll",
            @"SteamLibrary\steamapps\common\War Thunder\win64\nvngx_dlssd.dll",
            @"Steam\steamapps\common\War Thunder\win64\nvngx_dlssd.dll",
            @"Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077\bin\x64\nvngx_dlssd.dll",
            @"SteamLibrary\steamapps\common\Cyberpunk 2077\bin\x64\nvngx_dlssd.dll",
            @"Program Files (x86)\Steam\steamapps\common\PortalRTX\bin\nvngx_dlssd.dll",
            @"SteamLibrary\steamapps\common\PortalRTX\bin\nvngx_dlssd.dll",
        };
        foreach (var drive in DriveInfo.GetDrives())
        {
            if (!drive.IsReady || drive.DriveType != DriveType.Fixed) continue;
            foreach (var rel in suffixes)
            {
                var candidate = Path.Combine(drive.RootDirectory.FullName, rel);
                if (File.Exists(candidate)) return candidate;
            }
        }
        return null;
    }

    /// <summary>
    /// Downloads AMD's official signed `amd_fidelityfx_denoiser_dx12.dll` (and SDK 2.4.0 loader if missing)
    /// into `bin\fsr\`, verifying SHA-256 before moving into place.
    /// </summary>
    internal static async Task DownloadFsrDenoiserAsync(string cnfRoot, IProgress<int> percent, CancellationToken ct = default)
    {
        var toFetch = new List<(string Name, string Sha256, long Size)>();
        var loader = FsrLibraries.Files[0];
        var loaderPath = Path.Combine(FsrLibraries.Folder(cnfRoot), loader.Name);
        if (!File.Exists(loaderPath) || new FileInfo(loaderPath).Length == 0)
            toFetch.Add(loader);
        if (!HasFsrDenoiser(cnfRoot))
            toFetch.Add(DenoiserFiles[0]);
        if (toFetch.Count == 0)
        {
            percent.Report(100);
            return;
        }
        await VerifiedDownload.FetchAsync(FfxBaseUrl, toFetch, FsrLibraries.Folder(cnfRoot), percent, ct);
    }

    /// <summary>
    /// Downloads official NVIDIA DLSS 310.9.16 `nvngx_dlssd.dll` (46 MB) from NVIDIA's public DLSS SDK GitHub
    /// into `nvidia-dlss\nvngx_dlssd.dll`, verified by git blob SHA-1 before moving into place.
    /// </summary>
    internal static async Task<string> DownloadDlssdAsync(string cnfRoot, IProgress<int> percent, CancellationToken ct = default)
    {
        var dir = Path.Combine(cnfRoot, "nvidia-dlss");
        var files = new[] { (DlssdFileName, DlssdGitBlob, DlssdSize) };
        await VerifiedDownload.FetchAsync(DlssdBaseUrl, files, dir, percent, ct, gitBlob: true);
        return DlssdPath(cnfRoot);
    }

    /// <summary>
    /// Downloads and SHA-256 verifies `WrongGPU-0.6.5.zip` (MIT), extracts `WrongGPU-0.6.5.exe` into
    /// `bin\wronggpu\`, and extracts the embedded `wronggpu_runtime.dll` directly from its Win32 RCDATA resources.
    /// </summary>
    internal static async Task<(string? ExePath, bool RuntimeExtracted)> DownloadWrongGpuAsync(
        string cnfRoot, IProgress<int> percent, CancellationToken ct = default)
    {
        var dir = WrongGpuFolder(cnfRoot);
        Directory.CreateDirectory(dir);
        var zipPath = Path.Combine(dir, "WrongGPU-0.6.5.zip");
        var partPath = zipPath + ".part";
        try
        {
            using var http = new HttpClient { Timeout = TimeSpan.FromMinutes(10) };
            http.DefaultRequestHeaders.UserAgent.ParseAdd($"CNF-KittyGasm-Launcher/{Updater.LauncherVersion}");
            using (var resp = await http.GetAsync(WrongGpuReleaseUrl, HttpCompletionOption.ResponseHeadersRead, ct))
            {
                resp.EnsureSuccessStatusCode();
                var total = resp.Content.Headers.ContentLength ?? 92_715_420L;
                long done = 0;
                await using var input = await resp.Content.ReadAsStreamAsync(ct);
                await using var output = File.Create(partPath);
                var buffer = new byte[81920];
                int n, last = -1;
                while ((n = await input.ReadAsync(buffer, ct)) > 0)
                {
                    await output.WriteAsync(buffer.AsMemory(0, n), ct);
                    done += n;
                    var pct = total > 0 ? (int)Math.Clamp(done * 100 / total, 0, 99) : 0;
                    if (pct != last) { last = pct; percent.Report(pct); }
                }
            }

            await using (var fs = File.OpenRead(partPath))
            {
                var actual = Convert.ToHexString(await SHA256.HashDataAsync(fs, ct));
                if (!actual.Equals(WrongGpuZipSha256, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidDataException($"WrongGPU-0.6.5.zip SHA-256 mismatch ({actual.ToLowerInvariant()}).");
            }

            File.Move(partPath, zipPath, overwrite: true);
            await Task.Run(() => ZipFile.ExtractToDirectory(zipPath, dir, overwriteFiles: true), ct);
            File.Delete(zipPath);

            var exe = WrongGpuExe(cnfRoot);
            var extracted = exe != null && ExtractRuntimeFromExe(exe, WrongGpuRuntimeDll(cnfRoot));
            percent.Report(100);
            return (exe, extracted);
        }
        finally
        {
            if (File.Exists(partPath)) File.Delete(partPath);
        }
    }

    internal static string WrongGpuConverterExe(string cnfRoot)
        => Path.Combine(WrongGpuFolder(cnfRoot), "wronggpu-convert.exe");

    internal static string WrongGpuPresetFMap(string cnfRoot)
        => Path.Combine(WrongGpuFolder(cnfRoot), "preset-F.v1.map.json");

    /// <summary>
    /// Extracts our embedded MIT `wronggpu-convert.exe` and extended `preset-F.v1.map.json`
    /// (supporting both NVIDIA DLSS-RR v310.9.16 and v310.9.1) into `bin\wronggpu\`.
    /// </summary>
    internal static void EnsureConverterExtracted(string cnfRoot)
    {
        var dir = WrongGpuFolder(cnfRoot);
        Directory.CreateDirectory(dir);
        ExtractEmbeddedResource("wronggpu-convert.exe", WrongGpuConverterExe(cnfRoot));
        ExtractEmbeddedResource("preset-F.v1.map.json", WrongGpuPresetFMap(cnfRoot));
    }

    private static void ExtractEmbeddedResource(string fileName, string destPath)
    {
        var asm = System.Reflection.Assembly.GetExecutingAssembly();
        var resName = asm.GetManifestResourceNames()
            .FirstOrDefault(n => n.EndsWith("." + fileName, StringComparison.OrdinalIgnoreCase))
            ?? throw new InvalidOperationException($"Missing embedded resource: {fileName}");

        using var stream = asm.GetManifestResourceStream(resName)!;
        using var ms = new MemoryStream();
        stream.CopyTo(ms);
        var bytes = ms.ToArray();
        var wantHash = SHA256.HashData(bytes);

        if (File.Exists(destPath))
        {
            try
            {
                var existing = File.ReadAllBytes(destPath);
                if (SHA256.HashData(existing).AsSpan().SequenceEqual(wantHash))
                    return;
            }
            catch (IOException) { }
        }

        var tmp = destPath + ".tmp";
        File.WriteAllBytes(tmp, bytes);
        File.Move(tmp, destPath, overwrite: true);
    }

    /// <summary>
    /// Headlessly converts a user's `nvngx_dlssd.dll` (310.7 through 310.9.16) into Preset F `model.wgcm`
    /// using our embedded MIT `wronggpu-convert.exe` + updated `preset-F.v1.map.json`, writing `bin\wronggpu\model.wgcm`.
    /// </summary>
    internal static async Task<(bool Ok, string Output)> ConvertDlssdAsync(
        string cnfRoot, string dllPath, CancellationToken ct = default)
    {
        var exe = WrongGpuExe(cnfRoot);
        if (exe != null && File.Exists(exe) && !File.Exists(WrongGpuRuntimeDll(cnfRoot)))
            ExtractRuntimeFromExe(exe, WrongGpuRuntimeDll(cnfRoot));

        EnsureConverterExtracted(cnfRoot);
        var converter = WrongGpuConverterExe(cnfRoot);
        var mapPath = WrongGpuPresetFMap(cnfRoot);
        var outDir = WrongGpuFolder(cnfRoot);

        var start = new ProcessStartInfo(converter)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            WorkingDirectory = outDir,
        };
        start.ArgumentList.Add("--map");
        start.ArgumentList.Add(mapPath);
        start.ArgumentList.Add("--preset");
        start.ArgumentList.Add("F");
        start.ArgumentList.Add("--dll");
        start.ArgumentList.Add(dllPath);
        start.ArgumentList.Add("--out");
        start.ArgumentList.Add(outDir);

        using var p = Process.Start(start) ?? throw new InvalidOperationException("wronggpu-convert did not start.");
        var stdoutTask = p.StandardOutput.ReadToEndAsync(ct);
        var stderrTask = p.StandardError.ReadToEndAsync(ct);
        await p.WaitForExitAsync(ct);
        var combined = (await stdoutTask + "\n" + await stderrTask).Trim();

        if (p.ExitCode != 0)
            return (false, string.IsNullOrWhiteSpace(combined) ? $"wronggpu-convert exited with code {p.ExitCode}." : combined);

        var localModel = WrongGpuModelFile(cnfRoot);
        var shared = SharedWrongGpuModelFile();
        if (File.Exists(localModel) && !string.IsNullOrEmpty(shared))
        {
            try
            {
                Directory.CreateDirectory(Path.GetDirectoryName(shared)!);
                File.Copy(localModel, shared, overwrite: true);
            }
            catch (IOException) { }
        }

        return (HasWrongGpuModel(cnfRoot), combined);
    }

    /// <summary>
    /// Extracts the embedded `wronggpu_runtime.dll` (PE image exporting `WrongGPU_RrRuntimeV1`) from
    /// `WrongGPU-0.6.5.exe`'s Win32 `RCDATA` resources without executing the binary.
    /// </summary>
    internal static bool ExtractRuntimeFromExe(string exePath, string destDllPath)
    {
        const uint LOAD_LIBRARY_AS_DATAFILE = 0x00000002;
        const int RT_RCDATA = 10;
        var marker = Encoding.ASCII.GetBytes("WrongGPU_RrRuntimeV1");

        var hMod = LoadLibraryExW(exePath, IntPtr.Zero, LOAD_LIBRARY_AS_DATAFILE);
        if (hMod == IntPtr.Zero) return false;
        try
        {
            byte[]? found = null;
            EnumResNameProc cb = (module, type, name, lParam) =>
            {
                var hRes = FindResourceW(module, name, type);
                if (hRes == IntPtr.Zero) return true;
                var size = SizeofResource(module, hRes);
                if (size < 65_536) return true;
                var hData = LoadResource(module, hRes);
                if (hData == IntPtr.Zero) return true;
                var ptr = LockResource(hData);
                if (ptr == IntPtr.Zero) return true;

                // Quick PE magic ("MZ") check before copying buffer.
                if (Marshal.ReadByte(ptr, 0) != (byte)'M' || Marshal.ReadByte(ptr, 1) != (byte)'Z')
                    return true;

                var buf = new byte[size];
                Marshal.Copy(ptr, buf, 0, (int)size);
                if (buf.AsSpan().IndexOf(marker) >= 0)
                {
                    found = buf;
                    return false; // stop enumeration
                }
                return true;
            };

            EnumResourceNamesW(hMod, new IntPtr(RT_RCDATA), cb, IntPtr.Zero);
            GC.KeepAlive(cb);
            if (found == null) return false;

            Directory.CreateDirectory(Path.GetDirectoryName(destDllPath)!);
            var part = destDllPath + ".part";
            File.WriteAllBytes(part, found);
            File.Move(part, destDllPath, overwrite: true);
            return true;
        }
        finally
        {
            FreeLibrary(hMod);
        }
    }

    private delegate bool EnumResNameProc(IntPtr hModule, IntPtr lpszType, IntPtr lpszName, IntPtr lParam);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr LoadLibraryExW(string lpLibFileName, IntPtr hFile, uint dwFlags);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool FreeLibrary(IntPtr hLibModule);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool EnumResourceNamesW(IntPtr hModule, IntPtr lpszType, EnumResNameProc lpEnumFunc, IntPtr lParam);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr FindResourceW(IntPtr hModule, IntPtr lpName, IntPtr lpType);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint SizeofResource(IntPtr hModule, IntPtr hResInfo);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr LoadResource(IntPtr hModule, IntPtr hResInfo);

    [DllImport("kernel32.dll")]
    private static extern IntPtr LockResource(IntPtr hResData);
}
