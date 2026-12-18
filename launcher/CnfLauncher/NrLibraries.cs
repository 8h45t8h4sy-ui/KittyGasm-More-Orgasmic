using System.IO;
using System.IO.Compression;
using System.Net.Http;
using System.Security.Cryptography;

namespace CnfLauncher;

/// <summary>
/// DLSS 5 Neural Rendering for AMD (DLSSNR-AMD with ACO Mode, MIT): larp's kgnr.dll, the model extractor and the
/// network's shaders, in bin\dlssnr. The full package carries them; an update from v1.x does not, because the
/// v1.x launcher's updater copies only larp.exe and the launcher. So they are fetched from this project's own
/// GitHub release as one zip, kept only if its SHA-256 is the one here, and unpacked into bin. No NVIDIA file is
/// in it: the runtime DLL can be downloaded separately on demand into nvidia-dlss\ and then extracted into
/// bin\dlssnr\dlssnr-amd.
/// </summary>
internal static class NrLibraries
{
    private const string BaseUrl =
        "https://github.com/" + Updater.LibraryOwner + "/DLSSNR-AMD/releases/download/v0.0.7-kg2-rdna3";

    private const string ExtractorBaseUrl = BaseUrl;

    private static readonly (string Name, string Sha256, long Size)[] ExtractorFiles =
    {
        ("dlssnr_extract_model.exe", "76df50263ef00a0c5158d7fde725cdbb3f2d80d233044c0a2dd24061a9615c2b", 469_504),
    };

    private const string KgnrDllSha256 = "f0cd5e96695951e9f00febd67da49c617836444ddf6c8be2129b4d7ac36e2bb0";

    /// <summary>On-demand download URL for nvngx_dlssnr.dll (downloaded only when the user clicks Download Runtime).</summary>
    internal const string RuntimeUrl =
        "https://huggingface.co/Bandukids/DLSS-Runtimes/resolve/main/nvngx_dlssnr.dll";

    internal const string RuntimeFileName = "nvngx_dlssnr.dll";

    /// <summary>Where Download Runtime saves nvngx_dlssnr.dll before Find &amp; Inject extracts the model.</summary>
    internal static string RuntimePath(string cnfRoot) => Path.Combine(cnfRoot, "nvidia-dlss", RuntimeFileName);

    /// <summary>Download size, for the prompt.</summary>
    internal const string DownloadSize = "37 MB";

    private static readonly (string Name, string Sha256, long Size)[] Files =
    {
        ("DLSSNR-AMD-kg2-dlss5-amd.zip", "c3e02a36c49561e4e742080248798ce9072111c1322958d06e9879bbda175f93", 38_538_745),
    };

    /// <summary>
    /// Downloads the zip into bin\dlssnr-download, checked against its SHA-256 before it is used, unpacks it into
    /// bin (it holds bin\dlssnr\...) and removes the download. Preserves any existing dlssnr-amd.ini user settings.
    /// Reports progress in percent of the bytes.
    /// </summary>
    internal static async Task DownloadAsync(string cnfRoot, IProgress<int> percent, CancellationToken ct = default)
    {
        var bin = Path.Combine(cnfRoot, "bin");
        var iniPath = Path.Combine(bin, "dlssnr", "dlssnr-amd.ini");
        byte[]? existingIni = File.Exists(iniPath) ? await File.ReadAllBytesAsync(iniPath, ct) : null;
        var temp = Path.Combine(bin, "dlssnr-download");
        Directory.CreateDirectory(temp);
        await VerifiedDownload.FetchAsync(BaseUrl, Files, temp, percent, ct);
        var zip = Path.Combine(temp, Files[0].Name);
        await Task.Run(() => ZipFile.ExtractToDirectory(zip, bin, overwriteFiles: true), ct);
        if (existingIni != null) await File.WriteAllBytesAsync(iniPath, existingIni, ct);
        try { Directory.Delete(temp, recursive: true); } catch (IOException) { } catch (UnauthorizedAccessException) { }
        if (!IsExtractorCurrent(cnfRoot))
            await DownloadExtractorAsync(cnfRoot, new Progress<int>(_ => { }), ct);
    }

    internal static bool IsRuntimeCurrent(string cnfRoot)
    {
        var dll = Path.Combine(cnfRoot, "bin", "dlssnr", "kgnr.dll");
        var rdna3Manifest = Path.Combine(cnfRoot, "bin", "dlssnr", "dlssnr-amd", "shaders", "rdna3", "shader-constants.txt");
        if (!File.Exists(dll) || !File.Exists(rdna3Manifest)) return false;
        try
        {
            using var fs = File.OpenRead(dll);
            var actual = Convert.ToHexString(SHA256.HashData(fs));
            return actual.Equals(KgnrDllSha256, StringComparison.OrdinalIgnoreCase);
        }
        catch (IOException) { return false; }
        catch (UnauthorizedAccessException) { return false; }
    }

    internal static string ExtractorPath(string cnfRoot) =>
        Path.Combine(cnfRoot, "bin", "dlssnr", "model-tools", ExtractorFiles[0].Name);

    /// <summary>True when bin\dlssnr\model-tools\dlssnr_extract_model.exe matches the forked extractor SHA-256.</summary>
    internal static bool IsExtractorCurrent(string cnfRoot)
    {
        var path = ExtractorPath(cnfRoot);
        if (!File.Exists(path)) return false;
        try
        {
            using var fs = File.OpenRead(path);
            var actual = Convert.ToHexString(SHA256.HashData(fs));
            return actual.Equals(ExtractorFiles[0].Sha256, StringComparison.OrdinalIgnoreCase);
        }
        catch (IOException) { return false; }
        catch (UnauthorizedAccessException) { return false; }
    }

    /// <summary>
    /// Downloads the patched MIT dlssnr_extract_model.exe from our DLSSNR-AMD fork release, verified by SHA-256
    /// before replacing bin\dlssnr\model-tools\dlssnr_extract_model.exe.
    /// </summary>
    internal static Task DownloadExtractorAsync(string cnfRoot, IProgress<int> percent, CancellationToken ct = default)
    {
        var dir = Path.Combine(cnfRoot, "bin", "dlssnr", "model-tools");
        return VerifiedDownload.FetchAsync(ExtractorBaseUrl, ExtractorFiles, dir, percent, ct);
    }

    /// <summary>
    /// Downloads nvngx_dlssnr.dll into nvidia-dlss\ via a temporary .part file, checks the PE header, and moves it
    /// into place atomically. Reports live progress text.
    /// </summary>
    internal static async Task<string> DownloadRuntimeAsync(string cnfRoot, IProgress<string> status, CancellationToken ct = default)
    {
        var final = RuntimePath(cnfRoot);
        var dir = Path.GetDirectoryName(final)!;
        Directory.CreateDirectory(dir);
        var part = final + ".part";

        using var http = new HttpClient { Timeout = TimeSpan.FromMinutes(15) };
        http.DefaultRequestHeaders.UserAgent.ParseAdd($"CNF-KittyGasm-Launcher/{Updater.LauncherVersion}");

        try
        {
            using (var resp = await http.GetAsync(RuntimeUrl, HttpCompletionOption.ResponseHeadersRead, ct))
            {
                resp.EnsureSuccessStatusCode();
                var total = resp.Content.Headers.ContentLength ?? 0;
                await using var input = await resp.Content.ReadAsStreamAsync(ct);
                await using var output = File.Create(part);
                var buffer = new byte[81920];
                long done = 0;
                int n, lastPct = -1;
                long lastMb = -1;
                while ((n = await input.ReadAsync(buffer, ct)) > 0)
                {
                    await output.WriteAsync(buffer.AsMemory(0, n), ct);
                    done += n;
                    if (total > 0)
                    {
                        var pct = (int)Math.Clamp(done * 100 / total, 0, 99);
                        if (pct != lastPct)
                        {
                            lastPct = pct;
                            status.Report($"Downloading {RuntimeFileName}… {pct}% ({done >> 20} / {total >> 20} MB)");
                        }
                    }
                    else
                    {
                        var mb = done >> 20;
                        if (mb != lastMb)
                        {
                            lastMb = mb;
                            status.Report($"Downloading {RuntimeFileName}… {mb} MB");
                        }
                    }
                }
            }

            var info = new FileInfo(part);
            if (info.Length < 1_000_000)
                throw new InvalidDataException($"{RuntimeFileName} download was unexpectedly small ({info.Length:N0} bytes).");
            var magic = new byte[2];
            await using (var check = File.OpenRead(part))
            {
                if (await check.ReadAsync(magic, ct) < 2 || magic[0] != (byte)'M' || magic[1] != (byte)'Z')
                    throw new InvalidDataException($"{RuntimeFileName} is not a valid Windows DLL.");
            }

            File.Move(part, final, overwrite: true);
            return final;
        }
        finally
        {
            if (File.Exists(part))
            {
                try { File.Delete(part); } catch (IOException) { } catch (UnauthorizedAccessException) { }
            }
        }
    }
}
