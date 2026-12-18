using System.IO;

namespace CnfLauncher;

/// <summary>
/// Intel XeSS frame generation: files the package does not carry. Intel's libxess_fg.dll and libxell.dll from the
/// XeSS SDK repository on GitHub at a fixed commit (SDK 3.0.2), each kept only if its git blob id is the one Intel's
/// repository lists for it at that commit. They
/// go into bin\xess, where launch.ps1 points LARP_XESS_PATH. Intel Simplified Software License: redistributed
/// unmodified. Without them the game runs without XeSS frame generation.
/// </summary>
internal static class XessLibraries
{
    private const string BaseUrl = "https://github.com/intel/xess/raw/8fe81bdbbaf00b3c1b733fd0d830c333dc84e6f0/bin";

    /// <summary>Total download size, for the button.</summary>
    internal const string DownloadSize = "23 MB";

    /// <summary>File name, git blob id (at the commit above) and size in bytes.</summary>
    internal static readonly (string Name, string Sha256, long Size)[] Files =
    {
        ("libxess_fg.dll", "57a5da469d79e8dceea6af01961030219d391cdf", 22_957_432),
        ("libxell.dll", "c321c6c6cd148dc614e6a339a27976ce0874d2e7", 415_368),
    };

    internal static string Folder(string cnfRoot) => Path.Combine(cnfRoot, "bin", "xess");

    /// <summary>The files not in bin\xess (present and not empty; the download checks each one).</summary>
    internal static List<string> Missing(string cnfRoot)
    {
        var dir = Folder(cnfRoot);
        return Files.Select(f => f.Name)
            .Where(n => { var p = Path.Combine(dir, n); return !File.Exists(p) || new FileInfo(p).Length == 0; })
            .ToList();
    }

    internal static Task DownloadMissingAsync(string cnfRoot, IProgress<int> percent, CancellationToken ct = default)
        => VerifiedDownload.FetchAsync(BaseUrl, Files.Where(f => Missing(cnfRoot).Contains(f.Name)).ToList(), Folder(cnfRoot), percent, ct, gitBlob: true);
}
