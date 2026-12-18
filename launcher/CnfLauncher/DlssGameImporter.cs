using System.Diagnostics;
using System.IO;
using System.Text.RegularExpressions;

namespace CnfLauncher;

internal sealed class DlssGameScanResult
{
    internal string RootDir { get; }
    internal string? DlssNrPath { get; set; }
    internal string? DlssSrPath { get; set; }
    internal string? DlssRrPath { get; set; }
    internal string? DlssFgPath { get; set; }

    internal DlssGameScanResult(string rootDir)
    {
        RootDir = rootDir;
    }

    internal int FoundCount =>
        (DlssNrPath != null ? 1 : 0) +
        (DlssSrPath != null ? 1 : 0) +
        (DlssRrPath != null ? 1 : 0) +
        (DlssFgPath != null ? 1 : 0);
}

/// <summary>
/// Scans a DLSS 5 / DLSS game folder (such as War Thunder, Cyberpunk 2077, or Portal RTX) for
/// <c>nvngx_dlssnr.dll</c>, <c>nvngx_dlss.dll</c>, <c>nvngx_dlssd.dll</c>, and <c>nvngx_dlssg.dll</c>,
/// copies them into KittyGasm's own <c>nvidia-dlss\</c> storage, and extracts/converts them so the
/// source game can be uninstalled afterward without breaking DLSS 5 features.
/// </summary>
internal static class DlssGameImporter
{
    private const string NrDllName = "nvngx_dlssnr.dll";
    private const string SrDllName = "nvngx_dlss.dll";
    private const string RrDllName = "nvngx_dlssd.dll";
    private const string FgDllName = "nvngx_dlssg.dll";
    private const int MaxScanDepth = 6;

    /// <summary>
    /// Checks fixed drives and Steam libraryfolders.vdf manifests for a known DLSS 5 / DLSS game
    /// directory containing at least one DLSS DLL. Returns the first matching game root directory.
    /// </summary>
    internal static string? DetectKnownDlssGameFolder()
    {
        var gameRelatives = new[]
        {
            "War Thunder",
            "Cyberpunk 2077",
            "PortalRTX",
        };

        var steamCommonDirs = new List<string>();
        foreach (var drive in DriveInfo.GetDrives())
        {
            if (!drive.IsReady || drive.DriveType != DriveType.Fixed) continue;
            var root = drive.RootDirectory.FullName;

            var fixedSteamDirs = new[]
            {
                Path.Combine(root, "Program Files (x86)", "Steam"),
                Path.Combine(root, "SteamLibrary"),
                Path.Combine(root, "Steam"),
            };

            foreach (var steamDir in fixedSteamDirs)
            {
                steamCommonDirs.Add(Path.Combine(steamDir, "steamapps", "common"));
                var vdf = Path.Combine(steamDir, "steamapps", "libraryfolders.vdf");
                if (File.Exists(vdf))
                {
                    try
                    {
                        var text = File.ReadAllText(vdf);
                        foreach (Match m in Regex.Matches(text, "\"path\"\\s+\"([^\"]+)\"", RegexOptions.IgnoreCase))
                        {
                            var libRoot = m.Groups[1].Value.Replace(@"\\", @"\");
                            steamCommonDirs.Add(Path.Combine(libRoot, "steamapps", "common"));
                        }
                    }
                    catch (IOException) { }
                    catch (UnauthorizedAccessException) { }
                }
            }

            var standaloneWt = Path.Combine(root, "Games", "War Thunder");
            if (Directory.Exists(standaloneWt) && ScanGameFolder(standaloneWt).FoundCount > 0)
                return standaloneWt;
        }

        foreach (var common in steamCommonDirs.Distinct(StringComparer.OrdinalIgnoreCase))
        {
            if (!Directory.Exists(common)) continue;
            foreach (var game in gameRelatives)
            {
                var candidate = Path.Combine(common, game);
                if (Directory.Exists(candidate) && ScanGameFolder(candidate).FoundCount > 0)
                    return candidate;
            }
        }

        return null;
    }

    /// <summary>
    /// Safely scans <paramref name="rootDir"/> (up to depth 6, skipping reparse points) for
    /// DLSS 5 NR, SR, RR, and FG DLLs, picking the best x64 candidate for each.
    /// </summary>
    internal static DlssGameScanResult ScanGameFolder(string rootDir)
    {
        var result = new DlssGameScanResult(rootDir);
        if (string.IsNullOrWhiteSpace(rootDir) || !Directory.Exists(rootDir))
            return result;

        var nrCandidates = new List<string>();
        var srCandidates = new List<string>();
        var rrCandidates = new List<string>();
        var fgCandidates = new List<string>();

        var queue = new Queue<(string Dir, int Depth)>();
        queue.Enqueue((rootDir, 0));

        while (queue.Count > 0)
        {
            var (dir, depth) = queue.Dequeue();

            string[] files;
            try
            {
                files = Directory.GetFiles(dir, "nvngx_dlss*.dll", SearchOption.TopDirectoryOnly);
            }
            catch (UnauthorizedAccessException) { continue; }
            catch (IOException) { continue; }

            foreach (var f in files)
            {
                var name = Path.GetFileName(f);
                if (name.Equals(NrDllName, StringComparison.OrdinalIgnoreCase))
                    nrCandidates.Add(f);
                else if (name.Equals(SrDllName, StringComparison.OrdinalIgnoreCase))
                    srCandidates.Add(f);
                else if (name.Equals(RrDllName, StringComparison.OrdinalIgnoreCase))
                    rrCandidates.Add(f);
                else if (name.Equals(FgDllName, StringComparison.OrdinalIgnoreCase))
                    fgCandidates.Add(f);
            }

            if (depth >= MaxScanDepth) continue;

            string[] subDirs;
            try
            {
                subDirs = Directory.GetDirectories(dir);
            }
            catch (UnauthorizedAccessException) { continue; }
            catch (IOException) { continue; }

            foreach (var sub in subDirs)
            {
                try
                {
                    if ((File.GetAttributes(sub) & FileAttributes.ReparsePoint) != 0)
                        continue;
                }
                catch (IOException) { continue; }
                catch (UnauthorizedAccessException) { continue; }

                queue.Enqueue((sub, depth + 1));
            }
        }

        result.DlssNrPath = PickBestCandidate(nrCandidates);
        result.DlssSrPath = PickBestCandidate(srCandidates);
        result.DlssRrPath = PickBestCandidate(rrCandidates);
        result.DlssFgPath = PickBestCandidate(fgCandidates);
        return result;
    }

    internal static string GetFileVersionLabel(string path)
    {
        try
        {
            var v = FileVersionInfo.GetVersionInfo(path);
            if (v.FileMajorPart == 0 && v.FileMinorPart == 0 && v.FileBuildPart == 0 && v.FilePrivatePart == 0)
                return "unknown";
            return $"{v.FileMajorPart}.{v.FileMinorPart}.{v.FileBuildPart}.{v.FilePrivatePart}";
        }
        catch (IOException) { return "unknown"; }
        catch (UnauthorizedAccessException) { return "unknown"; }
    }

    internal static bool IsDlssgLiteVersion(string dllPath)
    {
        try
        {
            var v = FileVersionInfo.GetVersionInfo(dllPath);
            return v.FileMajorPart > 310 || (v.FileMajorPart == 310 && v.FileMinorPart >= 9);
        }
        catch (IOException) { return false; }
        catch (UnauthorizedAccessException) { return false; }
    }

    /// <summary>
    /// Atomically copies <paramref name="sourceDll"/> into KittyGasm's local <paramref name="destPath"/>
    /// via a temporary <c>.part</c> file so the source game directory is never referenced afterward.
    /// </summary>
    internal static string CopyDllToKittyStorage(string sourceDll, string destPath)
    {
        var fullSrc = Path.GetFullPath(sourceDll);
        var fullDst = Path.GetFullPath(destPath);
        if (fullSrc.Equals(fullDst, StringComparison.OrdinalIgnoreCase))
            return fullDst;

        var dir = Path.GetDirectoryName(fullDst)!;
        Directory.CreateDirectory(dir);
        var part = fullDst + ".part";
        try
        {
            File.Copy(fullSrc, part, overwrite: true);
            File.Move(part, fullDst, overwrite: true);
            return fullDst;
        }
        finally
        {
            if (File.Exists(part))
            {
                try { File.Delete(part); } catch (IOException) { }
            }
        }
    }

    /// <summary>
    /// Copies a detected <c>nvngx_dlssg.dll</c> into KittyGasm's own <c>nvidia-dlss\dlssg-lite\</c>
    /// (for 310.9+) or <c>nvidia-dlss\dlssg-full\</c> directory.
    /// </summary>
    internal static string StageDlssgDllToKittyStorage(string cnfRoot, string sourceDll)
    {
        var dest = IsDlssgLiteVersion(sourceDll)
            ? DlssgLibraries.LiteDll(cnfRoot)
            : DlssgLibraries.FullDll(cnfRoot);
        return CopyDllToKittyStorage(sourceDll, dest);
    }

    /// <summary>
    /// Extracts the DLSS 5 model from KittyGasm's local <paramref name="copiedDllPath"/> into
    /// <c>bin\dlssnr\dlssnr-amd\</c> using <c>dlssnr_extract_model.exe</c>.
    /// </summary>
    internal static async Task<(bool Ok, string Output)> ExtractDlssNrModelAsync(
        string cnfRoot, string copiedDllPath, CancellationToken ct = default)
    {
        var nrData = Path.Combine(cnfRoot, "bin", "dlssnr", "dlssnr-amd");
        Directory.CreateDirectory(nrData);

        var start = new ProcessStartInfo(NrLibraries.ExtractorPath(cnfRoot))
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        };
        start.ArgumentList.Add(copiedDllPath);
        start.ArgumentList.Add(nrData);

        using var p = Process.Start(start) ?? throw new InvalidOperationException("the model tool did not start");
        var stdout = p.StandardOutput.ReadToEndAsync(ct);
        var stderr = p.StandardError.ReadToEndAsync(ct);
        await p.WaitForExitAsync(ct);
        var output = (await stdout + "\n" + await stderr).Trim();

        var hasModel = File.Exists(Path.Combine(nrData, "dlssnr-small.bin")) ||
                       File.Exists(Path.Combine(nrData, "dlssnr.bin"));
        return (p.ExitCode == 0 && hasModel, output);
    }

    private static string? PickBestCandidate(List<string> candidates)
    {
        if (candidates.Count == 0) return null;
        return candidates
            .OrderByDescending(IsValidX64Pe)
            .ThenByDescending(GetVersionTuple)
            .ThenByDescending(p => p.Contains("win64", StringComparison.OrdinalIgnoreCase) ||
                                   p.Contains("x64", StringComparison.OrdinalIgnoreCase))
            .ThenByDescending(GetFileSizeSafe)
            .First();
    }

    private static bool IsValidX64Pe(string path)
    {
        try
        {
            using var fs = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite);
            if (fs.Length < 0x40) return false;
            Span<byte> hdr = stackalloc byte[0x40];
            if (fs.Read(hdr) < 0x40) return false;
            if (hdr[0] != (byte)'M' || hdr[1] != (byte)'Z') return false;
            int peOff = BitConverter.ToInt32(hdr[0x3C..0x40]);
            if (peOff < 0x40 || peOff + 6 > fs.Length) return false;
            fs.Position = peOff;
            Span<byte> pe = stackalloc byte[6];
            if (fs.Read(pe) < 6) return false;
            if (pe[0] != (byte)'P' || pe[1] != (byte)'E' || pe[2] != 0 || pe[3] != 0) return false;
            ushort machine = BitConverter.ToUInt16(pe[4..6]);
            return machine == 0x8664;
        }
        catch (IOException) { return false; }
        catch (UnauthorizedAccessException) { return false; }
    }

    private static (int Major, int Minor, int Build, int Private) GetVersionTuple(string path)
    {
        try
        {
            var v = FileVersionInfo.GetVersionInfo(path);
            return (v.FileMajorPart, v.FileMinorPart, v.FileBuildPart, v.FilePrivatePart);
        }
        catch (IOException) { return (0, 0, 0, 0); }
        catch (UnauthorizedAccessException) { return (0, 0, 0, 0); }
    }

    private static long GetFileSizeSafe(string path)
    {
        try { return new FileInfo(path).Length; }
        catch (IOException) { return 0; }
        catch (UnauthorizedAccessException) { return 0; }
    }
}
