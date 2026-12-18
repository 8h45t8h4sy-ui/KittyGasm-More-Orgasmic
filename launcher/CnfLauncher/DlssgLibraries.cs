using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Net.Http;
using System.Security.Cryptography;
using System.Text;
using System.Text.RegularExpressions;

namespace CnfLauncher;

/// <summary>
/// On-demand setup for NVIDIA DLSS Frame Generation (nvngx_dlssg.dll, 2x/3x/4x) on AMD RDNA 3 / RDNA 4 through
/// countervolts/d4r's native D3D12 host (<c>nvngx.dll_dlssg_host.dll</c>, DXIL route; no OptiScaler, no dxgi.dll).
/// 1. d4r nightly (SHA-256 verified): only <c>d4r/fg</c>, <c>d4r/tools/models/bin</c> (dxc, glslang), <c>d4r/ngx</c>,
///    <c>d4r/nvapi</c>, <c>d4r/licenses</c> and <c>d4r/d4r.ini</c> go into <c>bin\d4r\</c>.
/// 2. NVIDIA's own nvngx_dlssg.dll 310.7.0 (Full) and 310.9.16 (FG Lite) from the public DLSS SDK (hash verified),
///    or the player's own from a game.
/// 3. Kernel translation for this GPU (d4r's dlssg_setup.py + build_hlsl.py) into %LOCALAPPDATA%\d4r\nvxrt (RDNA 4)
///    or nvxrt-gfx11 (RDNA 3). Nothing NVIDIA-derived ships with CNF-KittyGasm.
/// </summary>
internal static class DlssgLibraries
{
    internal const string D4rZipUrl =
        "https://github.com/countervolts/d4r-nightly/releases/download/windows.11.30/d4r-nightly-20261130-windows.zip";
    private const string D4rZipSha256 = "b2b105a1a99742e77c2f3a0a44bbf0c140713be98fa6e48e9a918e63b4dea299";

    /// <summary>
    /// Patched countervolts/d4r@0d32020 DLSS-G host overlay (GPL-3.0): fixes the Agility SDK per-instance
    /// command-list vtable crash on Vulkan fallback, ships updated 0d32020 translator/t1 scripts, and
    /// configures dlssg_host.ini for the fast Vulkan compute route (Groups=1, QueuePriority=3).
    /// </summary>
    internal const string HostFixZipUrl =
        "https://github.com/" + Updater.RepoOwner + "/" + Updater.RepoName + "/releases/download/libs-dlssg-0d32020/d4r-dlssg-fix-0d32020.zip";
    private const string HostFixZipSha256 = "eb12fe0a929663453d526159aa638d0ca90e6de5c9007475f45fca187f5c4624";
    private const string PatchedHostSha256 = "2b7f8fc2b0a13c99c739b69852f817d4110d2c675b985a5adcd907bfe331150d";

    private const string FullBaseUrl =
        "https://raw.githubusercontent.com/NVIDIA/DLSS/a291cc7d2cc642a51566f3dfd5376f635cd1b284/lib/Windows_x86_64/rel";
    private const string FullSha256 = "135eaf0733c1e37381a8c28abcf7a862404a54132b81787c04e35d09efc5e36f";
    private const long FullSize = 7_519_856;
    private const string LiteGitBlob = "71b8070cdced79e8df3414060337c84d91e38422";
    private const long LiteSize = 7_506_544;
    internal const string DllName = "nvngx_dlssg.dll";

    private const string PythonUrl = "https://www.python.org/ftp/python/3.14.8/python-3.14.8-embed-amd64.zip";
    private const string PythonSha256 = "a93abe456ab01bd96d7a085b3cdb6566b3063f4241360d114142fbdb07f0a310";

    private static readonly string[] KeepPrefixes =
        { "d4r/fg/", "d4r/tools/models/bin/", "d4r/ngx/", "d4r/nvapi/", "d4r/licenses/" };

    internal static string D4rFolder(string cnfRoot) => Path.Combine(cnfRoot, "bin", "d4r");
    internal static string FgFolder(string cnfRoot) => Path.Combine(D4rFolder(cnfRoot), "fg", "dlssg");
    internal static string HostDll(string cnfRoot) => Path.Combine(FgFolder(cnfRoot), "nvngx.dll_dlssg_host.dll");
    internal static string HostIni(string cnfRoot) => Path.Combine(FgFolder(cnfRoot), "dlssg_host.ini");
    internal static string D4rIni(string cnfRoot) => Path.Combine(D4rFolder(cnfRoot), "d4r.ini");
    internal static string FullDll(string cnfRoot) => Path.Combine(cnfRoot, "nvidia-dlss", "dlssg-full", DllName);
    internal static string LiteDll(string cnfRoot) => Path.Combine(cnfRoot, "nvidia-dlss", "dlssg-lite", DllName);

    /// <summary>gfx12 for RX 9000 (RDNA 4), gfx11 for RX 7000 (RDNA 3), else null (DLSS-G via d4r is not offered).</summary>
    internal static string? ArchFor(string gpuName)
    {
        var n = gpuName.ToUpperInvariant();
        if (Regex.IsMatch(n, @"RX\s*9\d{3}|R9700|AI PRO R9")) return "gfx12";
        if (Regex.IsMatch(n, @"RX\s*7\d{3}|W7\d{3}|780M|760M|740M|890M|880M|8060S|8050S")) return "gfx11";
        return null;
    }

    internal static string CacheFolder(string arch)
    {
        var local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        return Path.Combine(local, "d4r", arch == "gfx12" ? "nvxrt" : "nvxrt-gfx11");
    }

    internal static bool HasHost(string cnfRoot) => File.Exists(HostDll(cnfRoot));

    /// <summary>True when the patched 0d32020 DLSS-G host DLL and dlssg_host.ini are installed.</summary>
    internal static bool HasPatchedHost(string cnfRoot)
    {
        try
        {
            var dll = HostDll(cnfRoot);
            if (!File.Exists(dll) || !File.Exists(HostIni(cnfRoot))) return false;
            using var fs = File.OpenRead(dll);
            var actual = Convert.ToHexString(SHA256.HashData(fs));
            return actual.Equals(PatchedHostSha256, StringComparison.OrdinalIgnoreCase);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            return false;
        }
    }

    internal static bool HasModels(string cnfRoot)
        => File.Exists(Path.Combine(FgFolder(cnfRoot), "full", DllName))
           && File.Exists(Path.Combine(FgFolder(cnfRoot), "lite", DllName));

    internal static bool HasCache(string arch)
    {
        try
        {
            var dir = CacheFolder(arch);
            var hlsl = Path.Combine(dir, "hlsl");
            return File.Exists(Path.Combine(dir, "setup-done.txt"))
                   && Directory.Exists(hlsl)
                   && Directory.GetFiles(hlsl, "*.hlsl").Length > 0;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            return false;
        }
    }

    internal static bool IsReady(string cnfRoot, string? arch)
        => arch != null && HasHost(cnfRoot) && HasModels(cnfRoot) && HasCache(arch) && BackendOn(cnfRoot);

    private static bool BackendOn(string cnfRoot)
    {
        try
        {
            var text = File.Exists(D4rIni(cnfRoot)) ? File.ReadAllText(D4rIni(cnfRoot)) : "";
            return Regex.IsMatch(SectionOf(text, "FrameGeneration"), @"(?mi)^\s*Backend\s*=\s*dlssg\b");
        }
        catch (IOException) { return false; }
    }

    /// <summary>The model the host runs (lite / full / auto), from d4r.ini (defaults to lite before setup).</summary>
    internal static string ReadModel(string cnfRoot)
    {
        try
        {
            if (!BackendOn(cnfRoot)) return "lite";
            var text = File.Exists(D4rIni(cnfRoot)) ? File.ReadAllText(D4rIni(cnfRoot)) : "";
            var m = Regex.Match(SectionOf(text, "FrameGeneration"), @"(?mi)^\s*Model\s*=\s*(\w+)");
            return m.Success ? m.Groups[1].Value.ToLowerInvariant() : "lite";
        }
        catch (IOException) { return "lite"; }
    }

    internal static string? FindGameDlssgDll()
    {
        var suffixes = new[]
        {
            @"Program Files (x86)\Steam\steamapps\common\War Thunder\win64\nvngx_dlssg.dll",
            @"SteamLibrary\steamapps\common\War Thunder\win64\nvngx_dlssg.dll",
            @"Steam\steamapps\common\War Thunder\win64\nvngx_dlssg.dll",
            @"Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077\bin\x64\nvngx_dlssg.dll",
            @"SteamLibrary\steamapps\common\Cyberpunk 2077\bin\x64\nvngx_dlssg.dll",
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

    /// <summary>Downloads the d4r nightly (SHA-256 verified) and extracts only the frame generation host and its tools.</summary>
    internal static async Task DownloadD4rAsync(string cnfRoot, IProgress<int> percent, CancellationToken ct = default)
    {
        var dir = D4rFolder(cnfRoot);
        Directory.CreateDirectory(dir);
        var zip = Path.Combine(dir, "d4r-nightly.zip");
        var part = zip + ".part";
        try
        {
            using var http = new HttpClient { Timeout = TimeSpan.FromMinutes(20) };
            http.DefaultRequestHeaders.UserAgent.ParseAdd($"CNF-KittyGasm-Launcher/{Updater.LauncherVersion}");
            using (var resp = await http.GetAsync(D4rZipUrl, HttpCompletionOption.ResponseHeadersRead, ct))
            {
                resp.EnsureSuccessStatusCode();
                var total = resp.Content.Headers.ContentLength ?? 300_000_000L;
                long done = 0;
                await using var input = await resp.Content.ReadAsStreamAsync(ct);
                await using var output = File.Create(part);
                var buffer = new byte[131072];
                int n, last = -1;
                while ((n = await input.ReadAsync(buffer, ct)) > 0)
                {
                    await output.WriteAsync(buffer.AsMemory(0, n), ct);
                    done += n;
                    var pct = (int)Math.Clamp(done * 95 / Math.Max(total, 1), 0, 94);
                    if (pct != last) { last = pct; percent.Report(pct); }
                }
            }
            await using (var fs = File.OpenRead(part))
            {
                var actual = Convert.ToHexString(await SHA256.HashDataAsync(fs, ct));
                if (!actual.Equals(D4rZipSha256, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidDataException($"d4r nightly SHA-256 mismatch ({actual.ToLowerInvariant()}).");
            }
            File.Move(part, zip, overwrite: true);
            await Task.Run(() =>
            {
                var bin = Path.Combine(cnfRoot, "bin");
                var binFull = Path.GetFullPath(bin + Path.DirectorySeparatorChar);
                using var archive = ZipFile.OpenRead(zip);
                foreach (var e in archive.Entries)
                {
                    var name = e.FullName.Replace('\\', '/');
                    if (name.EndsWith('/')) continue;
                    if (name != "d4r/d4r.ini" && !KeepPrefixes.Any(p => name.StartsWith(p, StringComparison.Ordinal))) continue;
                    var dest = Path.GetFullPath(Path.Combine(bin, name.Replace('/', Path.DirectorySeparatorChar)));
                    if (!dest.StartsWith(binFull, StringComparison.OrdinalIgnoreCase)) continue;
                    // A d4r.ini already set up keeps the player's settings.
                    if (name == "d4r/d4r.ini" && File.Exists(dest)) continue;
                    Directory.CreateDirectory(Path.GetDirectoryName(dest)!);
                    e.ExtractToFile(dest, overwrite: true);
                }
            }, ct);
            File.Delete(zip);
            await ApplyHostFixAsync(cnfRoot, new Progress<int>(p => percent.Report(95 + p * 5 / 100)), ct);
            percent.Report(100);
        }
        finally
        {
            if (File.Exists(part)) File.Delete(part);
        }
    }

    /// <summary>
    /// Downloads and applies the SHA-256 verified d4r@0d32020 DLSS-G AMD stability overlay (~564 KB)
    /// over <c>bin\d4r\</c> (patched host DLL, dlssg_host.ini, and updated translator/t1 scripts).
    /// </summary>
    internal static async Task ApplyHostFixAsync(string cnfRoot, IProgress<int>? percent = null, CancellationToken ct = default)
    {
        var dir = D4rFolder(cnfRoot);
        Directory.CreateDirectory(dir);
        var zip = Path.Combine(dir, "d4r-dlssg-fix-0d32020.zip");
        var part = zip + ".part";
        try
        {
            using var http = new HttpClient { Timeout = TimeSpan.FromMinutes(5) };
            http.DefaultRequestHeaders.UserAgent.ParseAdd($"CNF-KittyGasm-Launcher/{Updater.LauncherVersion}");
            using (var resp = await http.GetAsync(HostFixZipUrl, HttpCompletionOption.ResponseHeadersRead, ct))
            {
                resp.EnsureSuccessStatusCode();
                var total = resp.Content.Headers.ContentLength ?? 600_000L;
                long done = 0;
                await using var input = await resp.Content.ReadAsStreamAsync(ct);
                await using var output = File.Create(part);
                var buffer = new byte[65536];
                int n, last = -1;
                while ((n = await input.ReadAsync(buffer, ct)) > 0)
                {
                    await output.WriteAsync(buffer.AsMemory(0, n), ct);
                    done += n;
                    var pct = (int)Math.Clamp(done * 100 / Math.Max(total, 1), 0, 99);
                    if (pct != last) { last = pct; percent?.Report(pct); }
                }
            }
            await using (var fs = File.OpenRead(part))
            {
                var actual = Convert.ToHexString(await SHA256.HashDataAsync(fs, ct));
                if (!actual.Equals(HostFixZipSha256, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidDataException($"d4r host fix SHA-256 mismatch ({actual.ToLowerInvariant()}).");
            }
            File.Move(part, zip, overwrite: true);
            await Task.Run(() =>
            {
                var bin = Path.Combine(cnfRoot, "bin");
                var binFull = Path.GetFullPath(bin + Path.DirectorySeparatorChar);
                using var archive = ZipFile.OpenRead(zip);
                foreach (var e in archive.Entries)
                {
                    var name = e.FullName.Replace('\\', '/');
                    if (name.EndsWith('/') || !name.StartsWith("d4r/", StringComparison.Ordinal)) continue;
                    var dest = Path.GetFullPath(Path.Combine(bin, name.Replace('/', Path.DirectorySeparatorChar)));
                    if (!dest.StartsWith(binFull, StringComparison.OrdinalIgnoreCase)) continue;
                    Directory.CreateDirectory(Path.GetDirectoryName(dest)!);
                    e.ExtractToFile(dest, overwrite: true);
                }
            }, ct);
            File.Delete(zip);
            percent?.Report(100);
        }
        finally
        {
            if (File.Exists(part)) File.Delete(part);
        }
    }

    /// <summary>Downloads NVIDIA's DLSS-G 310.7.0 (Full) and 310.9.16 (FG Lite) from the public DLSS SDK, verified.</summary>
    internal static async Task DownloadModelsAsync(string cnfRoot, IProgress<int> percent, CancellationToken ct = default)
    {
        if (!File.Exists(FullDll(cnfRoot)))
            await VerifiedDownload.FetchAsync(FullBaseUrl, new[] { (DllName, FullSha256, FullSize) },
                Path.GetDirectoryName(FullDll(cnfRoot))!, new Progress<int>(p => percent.Report(p / 2)), ct);
        if (!File.Exists(LiteDll(cnfRoot)))
            await VerifiedDownload.FetchAsync(RrLibraries.Dlss310916BaseUrl, new[] { (DllName, LiteGitBlob, LiteSize) },
                Path.GetDirectoryName(LiteDll(cnfRoot))!, new Progress<int>(p => percent.Report(50 + p / 2)), ct, gitBlob: true);
        percent.Report(100);
    }

    /// <summary>A Python 3 to run d4r's translator: py -3, python, else python.org's embeddable build (verified).</summary>
    private static async Task<(string Exe, string[] Prefix)> FindPythonAsync(string cnfRoot, IProgress<string> status, CancellationToken ct)
    {
        foreach (var (exe, prefix) in new[] { ("py", new[] { "-3" }), ("python", Array.Empty<string>()) })
        {
            try
            {
                var (code, _) = await RunAsync(exe, prefix.Concat(new[] { "-c", "import sys; assert sys.version_info >= (3, 9)" }), null, null, ct);
                if (code == 0) return (exe, prefix);
            }
            catch (System.ComponentModel.Win32Exception) { }
        }
        var dir = Path.Combine(D4rFolder(cnfRoot), "python");
        var python = Path.Combine(dir, "python.exe");
        if (!File.Exists(python))
        {
            status.Report("Getting a private Python 3.14 for the kernel translator (~11 MB)…");
            Directory.CreateDirectory(dir);
            var zip = Path.Combine(dir, "python.zip");
            using (var http = new HttpClient { Timeout = TimeSpan.FromMinutes(5) })
            {
                http.DefaultRequestHeaders.UserAgent.ParseAdd($"CNF-KittyGasm-Launcher/{Updater.LauncherVersion}");
                await File.WriteAllBytesAsync(zip, await http.GetByteArrayAsync(PythonUrl, ct), ct);
            }
            var actual = Convert.ToHexString(SHA256.HashData(await File.ReadAllBytesAsync(zip, ct)));
            if (!actual.Equals(PythonSha256, StringComparison.OrdinalIgnoreCase))
            {
                File.Delete(zip);
                throw new InvalidDataException("Python embeddable SHA-256 mismatch.");
            }
            ZipFile.ExtractToDirectory(zip, dir, overwriteFiles: true);
            File.Delete(zip);
            // Without its ._pth file the embeddable build is a normal Python (the translator imports its own modules).
            foreach (var pth in Directory.GetFiles(dir, "python*._pth")) File.Delete(pth);
        }
        return (python, Array.Empty<string>());
    }

    private static async Task<(int Code, string Output)> RunAsync(
        string exe, IEnumerable<string> args, string? workDir, IDictionary<string, string>? env, CancellationToken ct)
    {
        var start = new ProcessStartInfo(exe)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        };
        if (workDir != null) start.WorkingDirectory = workDir;
        foreach (var a in args) start.ArgumentList.Add(a);
        if (env != null) foreach (var (k, v) in env) start.Environment[k] = v;
        using var p = Process.Start(start) ?? throw new InvalidOperationException(exe + " did not start.");
        var o = p.StandardOutput.ReadToEndAsync(ct);
        var e = p.StandardError.ReadToEndAsync(ct);
        await p.WaitForExitAsync(ct);
        return (p.ExitCode, (await o + "\n" + await e).Trim());
    }

    /// <summary>
    /// Translates both DLSS-G DLLs' kernels for this GPU, places them in <c>bin\d4r\fg\dlssg\full|lite</c> and turns the
    /// host on in d4r.ini (standalone: no next core, DXIL route). <paramref name="customFull"/> replaces the Full DLL
    /// (310.x from a game); the Lite DLL is always NVIDIA's 310.9.16.
    /// </summary>
    internal static async Task<(bool Ok, string Output)> SetupAsync(
        string cnfRoot, string arch, string model, string? customFull, IProgress<string> status, CancellationToken ct = default)
    {
        if (!HasHost(cnfRoot)) return (false, "d4r DLSS-G host is not installed — click Get d4r DLSS-G first.");
        if (!HasPatchedHost(cnfRoot))
        {
            status.Report("Applying d4r DLSS-G AMD stability fix (0.6 MB)…");
            await ApplyHostFixAsync(cnfRoot, null, ct);
        }
        var full = customFull ?? FullDll(cnfRoot);
        var lite = LiteDll(cnfRoot);
        if (!File.Exists(full) || !File.Exists(lite)) return (false, "nvngx_dlssg.dll (Full and Lite) are missing — download them first.");

        var fg = FgFolder(cnfRoot);
        var cache = CacheFolder(arch);
        var (python, prefix) = await FindPythonAsync(cnfRoot, status, ct);
        var env = new Dictionary<string, string>
        {
            ["PATH"] = string.Join(Path.PathSeparator, Path.Combine(fg, "bin"),
                Path.Combine(D4rFolder(cnfRoot), "tools", "models", "bin"), Environment.GetEnvironmentVariable("PATH") ?? ""),
            ["PYTHONUNBUFFERED"] = "1",
        };
        status.Report($"Translating DLSS-G kernels for {(arch == "gfx12" ? "RDNA 4" : "RDNA 3")} (a minute the first time)…");
        var (code, output) = await RunAsync(python, prefix.Concat(new[]
        {
            Path.Combine(fg, "tools", "dlssg_setup.py"), "--arch", arch, "--cache", cache,
            "--scan", Path.Combine(fg, "nvxrt-scan.exe"), full, lite,
        }), fg, env, ct);
        if (code != 0) return (false, output);

        status.Report("Writing the D3D12 (DXIL) kernel sources…");
        var (hlCode, hlOut) = await RunAsync(python, prefix.Concat(new[]
        {
            Path.Combine(fg, "translator", "build_hlsl.py"), cache,
        }), fg, env, ct);
        output += "\n" + hlOut;
        var hlslDir = Path.Combine(cache, "hlsl");
        var hlslCount = Directory.Exists(hlslDir) ? Directory.GetFiles(hlslDir, "*.hlsl").Length : 0;
        if (hlCode != 0 || hlslCount == 0)
            return (false, (output + $"\nbuild_hlsl.py failed (exit {hlCode}, {hlslCount} .hlsl files written).").Trim());

        Directory.CreateDirectory(Path.Combine(fg, "full"));
        Directory.CreateDirectory(Path.Combine(fg, "lite"));
        File.Copy(full, Path.Combine(fg, "full", DllName), overwrite: true);
        File.Copy(lite, Path.Combine(fg, "lite", DllName), overwrite: true);
        WriteIni(cnfRoot, true, model, cache);
        return (IsReady(cnfRoot, arch), output.Trim());
    }

    /// <summary>Sets d4r.ini [FrameGeneration] (Backend, Model, KernelCache), keeping everything else.</summary>
    internal static void WriteIni(string cnfRoot, bool on, string model, string? cache = null)
    {
        var path = D4rIni(cnfRoot);
        if (!File.Exists(path)) return;
        var text = File.ReadAllText(path);
        text = SetKey(text, "FrameGeneration", "Backend", on ? "dlssg" : "off");
        text = SetKey(text, "FrameGeneration", "Model", model is "full" or "lite" or "auto" ? model : "lite");
        if (cache != null) text = SetKey(text, "FrameGeneration", "KernelCache", cache);
        File.WriteAllText(path, text, new UTF8Encoding(false));
    }

    private static string SectionOf(string text, string section)
    {
        var m = Regex.Match(text, $@"(?ms)^\s*\[{section}\]\s*$(.*?)(?=^\s*\[|\z)");
        return m.Success ? m.Groups[1].Value : "";
    }

    private static string SetKey(string text, string section, string key, string value)
    {
        var nl = text.Contains("\r\n") ? "\r\n" : "\n";
        var sec = Regex.Match(text, $@"(?ms)^\s*\[{section}\]\s*$(.*?)(?=^\s*\[|\z)");
        if (!sec.Success)
            return text.TrimEnd('\r', '\n') + nl + nl + $"[{section}]{nl}{key} = {value}{nl}";
        var body = sec.Groups[1];
        var line = new Regex($@"(?mi)^(\s*{key}\s*=)[^\r\n]*");
        var newBody = line.IsMatch(body.Value)
            ? line.Replace(body.Value, m => m.Groups[1].Value + " " + value, 1)
            : body.Value.TrimEnd('\r', '\n') + nl + $"{key} = {value}" + nl + nl;
        return text[..body.Index] + newBody + text[(body.Index + body.Length)..];
    }
}
