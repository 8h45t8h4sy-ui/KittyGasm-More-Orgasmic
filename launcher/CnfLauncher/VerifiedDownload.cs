using System.IO;
using System.Net.Http;
using System.Security.Cryptography;

namespace CnfLauncher;

/// <summary>
/// Downloads files the package does not carry (AMD FSR, Intel XeSS) from their makers' own GitHub at a fixed commit.
/// Each is written as name.part, checked against its SHA-256 and only then renamed into place, so an interrupted or
/// wrong download never leaves a file the game would load. Reports overall progress in percent of the bytes.
/// With gitBlob the hash given is the file's git blob id (SHA-1 of "blob {size}\0" and the bytes), as the maker's
/// repository lists it.
/// </summary>
internal static class VerifiedDownload
{
    internal static async Task FetchAsync(
        string baseUrl,
        IReadOnlyList<(string Name, string Sha256, long Size)> files,
        string dir,
        IProgress<int> percent,
        CancellationToken ct = default,
        bool gitBlob = false)
    {
        Directory.CreateDirectory(dir);
        long total = files.Sum(f => f.Size), done = 0;

        using var http = new HttpClient { Timeout = TimeSpan.FromMinutes(10) };
        http.DefaultRequestHeaders.UserAgent.ParseAdd($"CNF-KittyGasm-Launcher/{Updater.LauncherVersion}");

        foreach (var f in files)
        {
            var final = Path.Combine(dir, f.Name);
            var part = final + ".part";
            try
            {
                using (var resp = await http.GetAsync($"{baseUrl}/{f.Name}", HttpCompletionOption.ResponseHeadersRead, ct))
                {
                    resp.EnsureSuccessStatusCode();
                    await using var input = await resp.Content.ReadAsStreamAsync(ct);
                    await using var output = File.Create(part);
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

                var actual = gitBlob ? await GitBlobIdAsync(part, ct) : await Sha256Async(part, ct);
                if (!actual.Equals(f.Sha256, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidDataException(
                        $"{f.Name} is not the file expected ({(gitBlob ? "git blob" : "SHA-256")} {actual.ToLowerInvariant()}, expected {f.Sha256}).");
                File.Move(part, final, overwrite: true);
            }
            finally
            {
                if (File.Exists(part)) File.Delete(part);
            }
        }
        percent.Report(100);
    }

    private static async Task<string> Sha256Async(string path, CancellationToken ct)
    {
        await using var fs = File.OpenRead(path);
        return Convert.ToHexString(await SHA256.HashDataAsync(fs, ct));
    }

    private static async Task<string> GitBlobIdAsync(string path, CancellationToken ct)
    {
        using var sha1 = IncrementalHash.CreateHash(HashAlgorithmName.SHA1);
        await using var fs = File.OpenRead(path);
        sha1.AppendData(System.Text.Encoding.ASCII.GetBytes($"blob {fs.Length}\0"));
        var buffer = new byte[81920];
        int n;
        while ((n = await fs.ReadAsync(buffer, ct)) > 0) sha1.AppendData(buffer, 0, n);
        return Convert.ToHexString(sha1.GetHashAndReset());
    }
}
