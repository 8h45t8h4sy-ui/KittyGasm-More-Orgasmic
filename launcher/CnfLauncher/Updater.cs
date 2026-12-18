using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Net.Http;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;
using System.Xml.Linq;

namespace CnfLauncher;

internal sealed record ReleaseAsset(string Name, string DownloadUrl, long Size);

internal sealed record ReleaseInfo(
    string TagName,
    Version ParsedVersion,
    string HtmlUrl,
    ReleaseAsset? UpdateZip,
    ReleaseAsset? Checksums,
    ReleaseAsset? LauncherExe,
    ReleaseAsset? LarpExe,
    string Title = "",
    DateTimeOffset? PublishedAt = null,
    bool IsPrerelease = false,
    bool AssetsLoaded = true);

internal sealed record UpdateCheckResult(
    Version CurrentVersion,
    ReleaseInfo? Latest,
    bool UpdateAvailable,
    string? Error);

internal static class Updater
{
    public const string LauncherVersion = "2.1.3";
    public const string RepoOwner = "8h45t8h4sy-ui";
    /// <summary>The account that hosts the DLSSNR-AMD fork the launcher downloads.</summary>
    public const string LibraryOwner = "hawttawtyprincess";
    public const string RepoName = "KittyGasm-More-Orgasmic";

    private static readonly string LatestReleaseWebUrl =
        $"https://github.com/{RepoOwner}/{RepoName}/releases/latest";

    private static readonly string LatestReleaseApi =
        $"https://api.github.com/repos/{RepoOwner}/{RepoName}/releases/latest";

    private static readonly string AllReleasesApi =
        $"https://api.github.com/repos/{RepoOwner}/{RepoName}/releases?per_page=30";

    private static readonly string ReleasesAtomUrl =
        $"https://github.com/{RepoOwner}/{RepoName}/releases.atom";

    public static readonly string ReleasesPageUrl =
        $"https://github.com/{RepoOwner}/{RepoName}/releases";

    private static readonly HttpClient Http = CreateHttpClient();

    private static HttpClient CreateHttpClient()
    {
        var handler = new HttpClientHandler
        {
            AllowAutoRedirect = true,
            AutomaticDecompression = System.Net.DecompressionMethods.GZip | System.Net.DecompressionMethods.Deflate
        };
        var client = new HttpClient(handler) { Timeout = TimeSpan.FromSeconds(15) };
        client.DefaultRequestHeaders.UserAgent.ParseAdd($"CNF-KittyGasm-Launcher/{LauncherVersion}");
        return client;
    }

    public static Version? TryParseSemVer(string? raw)
    {
        if (string.IsNullOrWhiteSpace(raw)) return null;
        var m = Regex.Match(raw, @"v?(\d+)\.(\d+)(?:\.(\d+))?");
        if (!m.Success) return null;
        var major = int.Parse(m.Groups[1].Value);
        var minor = int.Parse(m.Groups[2].Value);
        var patch = m.Groups[3].Success ? int.Parse(m.Groups[3].Value) : 0;
        return new Version(major, minor, patch);
    }

    public static Version GetInstalledVersion(string buildTxtPath)
    {
        var launcherVer = TryParseSemVer(LauncherVersion) ?? new Version(1, 0, 2);
        try
        {
            if (File.Exists(buildTxtPath))
            {
                var buildVer = TryParseSemVer(File.ReadAllText(buildTxtPath));
                if (buildVer != null)
                    return buildVer;
            }
        }
        catch { }
        return launcherVer;
    }

    public static string GetInstalledTag(string buildTxtPath)
    {
        try
        {
            if (File.Exists(buildTxtPath))
            {
                var firstLine = File.ReadLines(buildTxtPath).FirstOrDefault()?.Trim() ?? "";
                var m = Regex.Match(firstLine, @"v\d+\.\d+(?:\.\d+)?(?:-[0-9A-Za-z.-]+)?");
                if (m.Success) return m.Value;
                if (!string.IsNullOrWhiteSpace(firstLine))
                {
                    var dash = firstLine.IndexOf(" - ", StringComparison.Ordinal);
                    return dash > 0 ? firstLine[..dash].Trim() : firstLine;
                }
            }
        }
        catch { }
        return "v" + LauncherVersion;
    }

    public static string FormatVersion(Version v) =>
        $"v{v.Major}.{v.Minor}.{(v.Build >= 0 ? v.Build : 0)}";

    public static bool IsPreReleaseTag(string? tag) =>
        !string.IsNullOrWhiteSpace(tag) && Regex.IsMatch(tag, @"v?\d+\.\d+(?:\.\d+)?-[0-9A-Za-z]");

    public static bool IsNewerRelease(string currentTag, Version currentVer, string remoteTag, Version remoteVer)
    {
        var cmp = remoteVer.CompareTo(currentVer);
        if (cmp != 0) return cmp > 0;
        // Same base version: final release (no pre-release suffix) is newer than a pre-release (-alpha/-beta).
        return IsPreReleaseTag(currentTag) && !IsPreReleaseTag(remoteTag);
    }

    public static async Task<UpdateCheckResult> CheckLatestReleaseAsync(string buildTxtPath, CancellationToken ct = default)
    {
        var current = GetInstalledVersion(buildTxtPath);
        var currentTag = GetInstalledTag(buildTxtPath);

        // 1. Primary path: rate-limit-free github.com /releases/latest redirect (never hits 60/hr API 403).
        string? webError = null;
        try
        {
            var webInfo = await CheckViaWebRedirectAsync(currentTag, current, ct);
            if (webInfo != null)
            {
                return new UpdateCheckResult(current, webInfo, IsNewerRelease(currentTag, current, webInfo.TagName, webInfo.ParsedVersion), null);
            }
        }
        catch (Exception ex)
        {
            webError = ex.Message;
        }

        // 2. Fallback: GitHub REST API (if web redirect did not resolve a /releases/tag/<ver> URL).
        try
        {
            var apiInfo = await CheckViaApiAsync(LatestReleaseApi, ct);
            if (apiInfo != null)
            {
                return new UpdateCheckResult(current, apiInfo, IsNewerRelease(currentTag, current, apiInfo.TagName, apiInfo.ParsedVersion), null);
            }
            return new UpdateCheckResult(current, null, false, webError ?? "No published GitHub releases found.");
        }
        catch (Exception ex)
        {
            return new UpdateCheckResult(current, null, false, webError ?? ex.Message);
        }
    }

    private static async Task<ReleaseInfo?> CheckViaWebRedirectAsync(string currentTag, Version current, CancellationToken ct)
    {
        using var req = new HttpRequestMessage(HttpMethod.Get, LatestReleaseWebUrl);
        using var resp = await Http.SendAsync(req, HttpCompletionOption.ResponseHeadersRead, ct);
        if (!resp.IsSuccessStatusCode)
            throw new HttpRequestException($"GitHub returned HTTP {(int)resp.StatusCode}");

        var finalUrl = resp.RequestMessage?.RequestUri?.AbsoluteUri ?? "";
        var tagMatch = Regex.Match(finalUrl, @"/releases/tag/([^/?#]+)", RegexOptions.IgnoreCase);
        if (!tagMatch.Success)
            return null;

        var tag = Uri.UnescapeDataString(tagMatch.Groups[1].Value);
        var remoteVer = TryParseSemVer(tag);
        if (remoteVer == null)
            return null;

        if (!IsNewerRelease(currentTag, current, tag, remoteVer))
        {
            return new ReleaseInfo(tag, remoteVer, finalUrl, null, null, null, null);
        }

        // Probe standard KittyGasm-More-Orgasmic release asset URLs via rate-limit-free HEAD requests.
        var dlBase = $"https://github.com/{RepoOwner}/{RepoName}/releases/download/{Uri.EscapeDataString(tag)}";
        var zipName = $"KittyGasm-More-Orgasmic-{tag}-update.zip";
        var updateZip = await ProbeAssetAsync(zipName, $"{dlBase}/{zipName}", ct);
        var checksums = await ProbeAssetAsync("SHA256SUMS.txt", $"{dlBase}/SHA256SUMS.txt", ct);
        ReleaseAsset? larpExe = null;
        ReleaseAsset? launcherExe = null;
        if (updateZip == null)
        {
            larpExe = await ProbeAssetAsync("larp.exe", $"{dlBase}/larp.exe", ct);
            launcherExe = await ProbeAssetAsync("CnfLauncher.exe", $"{dlBase}/CnfLauncher.exe", ct);
        }

        // If none of the standard asset names matched, try the tag API as a last resort.
        if (updateZip == null && larpExe == null && launcherExe == null)
        {
            try
            {
                var apiTag = await CheckViaApiAsync(
                    $"https://api.github.com/repos/{RepoOwner}/{RepoName}/releases/tags/{Uri.EscapeDataString(tag)}",
                    ct);
                if (apiTag != null) return apiTag;
            }
            catch { }
        }

        return new ReleaseInfo(tag, remoteVer, finalUrl, updateZip, checksums, launcherExe, larpExe);
    }

    public static async Task<(IReadOnlyList<ReleaseInfo> Releases, string? Error)> ListReleasesAsync(CancellationToken ct = default)
    {
        string? apiError = null;
        try
        {
            var apiReleases = await ListReleasesViaApiAsync(ct);
            if (apiReleases.Count > 0)
                return (apiReleases, null);
        }
        catch (Exception ex)
        {
            apiError = ex.Message;
        }

        // Rate-limit-free fallback: github.com releases.atom XML feed (assets probed on demand when installing).
        try
        {
            var atomReleases = await ListReleasesViaAtomAsync(ct);
            if (atomReleases.Count > 0)
                return (atomReleases, null);
            return (Array.Empty<ReleaseInfo>(), apiError ?? "No published GitHub releases found.");
        }
        catch (Exception ex)
        {
            return (Array.Empty<ReleaseInfo>(), apiError ?? ex.Message);
        }
    }

    public static async Task<ReleaseInfo> ResolveReleaseAssetsAsync(ReleaseInfo release, CancellationToken ct = default)
    {
        if (release.AssetsLoaded && (release.UpdateZip != null || release.LarpExe != null || release.LauncherExe != null))
            return release;

        var dlBase = $"https://github.com/{RepoOwner}/{RepoName}/releases/download/{Uri.EscapeDataString(release.TagName)}";
        var zipName = $"KittyGasm-More-Orgasmic-{release.TagName}-update.zip";
        var updateZip = await ProbeAssetAsync(zipName, $"{dlBase}/{zipName}", ct);
        var checksums = await ProbeAssetAsync("SHA256SUMS.txt", $"{dlBase}/SHA256SUMS.txt", ct);
        ReleaseAsset? larpExe = null;
        ReleaseAsset? launcherExe = null;
        if (updateZip == null)
        {
            larpExe = await ProbeAssetAsync("larp.exe", $"{dlBase}/larp.exe", ct);
            launcherExe = await ProbeAssetAsync("CnfLauncher.exe", $"{dlBase}/CnfLauncher.exe", ct);
        }

        if (updateZip == null && larpExe == null && launcherExe == null)
        {
            try
            {
                var apiTag = await CheckViaApiAsync(
                    $"https://api.github.com/repos/{RepoOwner}/{RepoName}/releases/tags/{Uri.EscapeDataString(release.TagName)}",
                    ct);
                if (apiTag != null) return apiTag;
            }
            catch { }
        }

        return release with
        {
            UpdateZip = updateZip,
            Checksums = checksums,
            LauncherExe = launcherExe,
            LarpExe = larpExe,
            AssetsLoaded = true,
        };
    }

    private static async Task<List<ReleaseInfo>> ListReleasesViaApiAsync(CancellationToken ct)
    {
        using var req = new HttpRequestMessage(HttpMethod.Get, AllReleasesApi);
        req.Headers.Accept.ParseAdd("application/vnd.github+json");
        using var resp = await Http.SendAsync(req, HttpCompletionOption.ResponseHeadersRead, ct);
        if (!resp.IsSuccessStatusCode)
            throw new HttpRequestException($"GitHub API returned HTTP {(int)resp.StatusCode}");

        await using var stream = await resp.Content.ReadAsStreamAsync(ct);
        using var doc = await JsonDocument.ParseAsync(stream, cancellationToken: ct);
        var list = new List<ReleaseInfo>();
        if (doc.RootElement.ValueKind != JsonValueKind.Array)
            return list;

        foreach (var el in doc.RootElement.EnumerateArray())
        {
            if (el.TryGetProperty("draft", out var draftEl) && draftEl.ValueKind == JsonValueKind.True)
                continue;
            var info = ParseReleaseElement(el);
            if (info != null && (info.UpdateZip != null || info.LarpExe != null || info.LauncherExe != null))
                list.Add(info);
        }

        list.Sort(CompareReleasesDescending);
        return list;
    }

    private static async Task<List<ReleaseInfo>> ListReleasesViaAtomAsync(CancellationToken ct)
    {
        using var req = new HttpRequestMessage(HttpMethod.Get, ReleasesAtomUrl);
        using var resp = await Http.SendAsync(req, HttpCompletionOption.ResponseHeadersRead, ct);
        if (!resp.IsSuccessStatusCode)
            throw new HttpRequestException($"GitHub releases feed returned HTTP {(int)resp.StatusCode}");

        var xml = await resp.Content.ReadAsStringAsync(ct);
        var doc = XDocument.Parse(xml);
        XNamespace atom = "http://www.w3.org/2005/Atom";
        var list = new List<ReleaseInfo>();
        var seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);

        foreach (var entry in doc.Descendants(atom + "entry"))
        {
            var href = entry.Element(atom + "link")?.Attribute("href")?.Value ?? "";
            var m = Regex.Match(href, @"/releases/tag/([^/?#]+)", RegexOptions.IgnoreCase);
            if (!m.Success) continue;

            var tag = Uri.UnescapeDataString(m.Groups[1].Value);
            var ver = TryParseSemVer(tag);
            if (ver == null || !seen.Add(tag)) continue;

            var title = (entry.Element(atom + "title")?.Value ?? tag).Trim();
            DateTimeOffset? updated = DateTimeOffset.TryParse(entry.Element(atom + "updated")?.Value, out var dt)
                ? dt : null;
            var isPre = tag.Contains('-', StringComparison.Ordinal)
                || title.Contains("alpha", StringComparison.OrdinalIgnoreCase)
                || title.Contains("beta", StringComparison.OrdinalIgnoreCase)
                || title.Contains("pre-release", StringComparison.OrdinalIgnoreCase);

            var fullUrl = href.StartsWith("http", StringComparison.OrdinalIgnoreCase)
                ? href
                : "https://github.com" + href;

            list.Add(new ReleaseInfo(
                tag, ver, fullUrl,
                UpdateZip: null, Checksums: null, LauncherExe: null, LarpExe: null,
                Title: title, PublishedAt: updated, IsPrerelease: isPre, AssetsLoaded: false));
        }

        list.Sort(CompareReleasesDescending);
        return list;
    }

    private static int CompareReleasesDescending(ReleaseInfo a, ReleaseInfo b)
    {
        var verCmp = b.ParsedVersion.CompareTo(a.ParsedVersion);
        if (verCmp != 0) return verCmp;
        // Same base semver: prefer stable over pre-release, then newer publish date.
        if (a.IsPrerelease != b.IsPrerelease) return a.IsPrerelease ? 1 : -1;
        return Nullable.Compare(b.PublishedAt, a.PublishedAt);
    }

    private static async Task<ReleaseAsset?> ProbeAssetAsync(string name, string url, CancellationToken ct)
    {
        try
        {
            using var req = new HttpRequestMessage(HttpMethod.Head, url);
            using var resp = await Http.SendAsync(req, HttpCompletionOption.ResponseHeadersRead, ct);
            if (!resp.IsSuccessStatusCode) return null;
            var size = resp.Content.Headers.ContentLength ?? 0L;
            return new ReleaseAsset(name, url, size);
        }
        catch
        {
            return null;
        }
    }

    private static async Task<ReleaseInfo?> CheckViaApiAsync(string apiUrl, CancellationToken ct)
    {
        using var req = new HttpRequestMessage(HttpMethod.Get, apiUrl);
        req.Headers.Accept.ParseAdd("application/vnd.github+json");
        using var resp = await Http.SendAsync(req, HttpCompletionOption.ResponseHeadersRead, ct);
        if (!resp.IsSuccessStatusCode)
        {
            throw new HttpRequestException($"GitHub API returned HTTP {(int)resp.StatusCode}");
        }

        await using var stream = await resp.Content.ReadAsStreamAsync(ct);
        using var doc = await JsonDocument.ParseAsync(stream, cancellationToken: ct);
        return ParseReleaseElement(doc.RootElement);
    }

    private static ReleaseInfo? ParseReleaseElement(JsonElement root)
    {
        var tag = root.TryGetProperty("tag_name", out var tagEl) ? tagEl.GetString() ?? "" : "";
        var htmlUrl = root.TryGetProperty("html_url", out var urlEl) ? urlEl.GetString() ?? ReleasesPageUrl : ReleasesPageUrl;
        var title = root.TryGetProperty("name", out var nameEl) ? (nameEl.GetString() ?? "").Trim() : "";
        var isPre = root.TryGetProperty("prerelease", out var preEl) && preEl.ValueKind == JsonValueKind.True;
        DateTimeOffset? publishedAt = null;
        if (root.TryGetProperty("published_at", out var pubEl) &&
            DateTimeOffset.TryParse(pubEl.GetString(), out var parsedDate))
        {
            publishedAt = parsedDate;
        }
        var remoteVer = TryParseSemVer(tag);
        if (remoteVer == null) return null;

        ReleaseAsset? updateZip = null;
        ReleaseAsset? checksums = null;
        ReleaseAsset? launcherExe = null;
        ReleaseAsset? larpExe = null;

        if (root.TryGetProperty("assets", out var assetsEl) && assetsEl.ValueKind == JsonValueKind.Array)
        {
            foreach (var a in assetsEl.EnumerateArray())
            {
                var name = a.TryGetProperty("name", out var nEl) ? nEl.GetString() ?? "" : "";
                var dl = a.TryGetProperty("browser_download_url", out var dEl) ? dEl.GetString() ?? "" : "";
                var size = a.TryGetProperty("size", out var sEl) && sEl.TryGetInt64(out var sVal) ? sVal : 0L;
                if (string.IsNullOrEmpty(name) || string.IsNullOrEmpty(dl)) continue;

                var asset = new ReleaseAsset(name, dl, size);
                if (name.EndsWith("-update.zip", StringComparison.OrdinalIgnoreCase) ||
                    (updateZip == null && name.EndsWith(".zip", StringComparison.OrdinalIgnoreCase) &&
                     !name.Contains("dlss", StringComparison.OrdinalIgnoreCase)))
                {
                    updateZip = asset;
                }
                else if (name.Equals("SHA256SUMS.txt", StringComparison.OrdinalIgnoreCase))
                {
                    checksums = asset;
                }
                else if (name.Equals("CnfLauncher.exe", StringComparison.OrdinalIgnoreCase))
                {
                    launcherExe = asset;
                }
                else if (name.Equals("larp.exe", StringComparison.OrdinalIgnoreCase))
                {
                    larpExe = asset;
                }
            }
        }

        return new ReleaseInfo(tag, remoteVer, htmlUrl, updateZip, checksums, launcherExe, larpExe, title, publishedAt, isPre, AssetsLoaded: true);
    }

    public static async Task DownloadAndStageUpdateAsync(
        ReleaseInfo release,
        string cnfRoot,
        IProgress<string> statusProgress,
        CancellationToken ct = default,
        bool keepLauncher = false)
    {
        if (!release.AssetsLoaded)
        {
            statusProgress.Report($"Resolving download files for {release.TagName}…");
            release = await ResolveReleaseAssetsAsync(release, ct);
        }

        var stagingRoot = Path.Combine(
            Path.GetTempPath(),
            $"CNF-KittyGasm-Update-{release.ParsedVersion}-{Guid.NewGuid():N}");
        var payloadDir = Path.Combine(stagingRoot, "payload");
        Directory.CreateDirectory(payloadDir);

        Dictionary<string, string>? expectedHashes = null;
        if (release.Checksums != null)
        {
            try
            {
                statusProgress.Report("Downloading SHA-256 checksums…");
                var sumText = await Http.GetStringAsync(release.Checksums.DownloadUrl, ct);
                expectedHashes = ParseSha256Sums(sumText);
            }
            catch
            {
                // Proceed without checksum file if unavailable, still verify zip integrity
            }
        }

        if (release.UpdateZip != null)
        {
            var zipPath = Path.Combine(stagingRoot, release.UpdateZip.Name);
            await DownloadFileWithProgressAsync(
                release.UpdateZip.DownloadUrl,
                zipPath,
                release.UpdateZip.Size,
                pct => statusProgress.Report($"Downloading {release.TagName} ({pct}%)…"),
                ct);

            VerifyHashIfPresent(zipPath, release.UpdateZip.Name, expectedHashes);

            statusProgress.Report("Extracting release package…");
            ExtractZipSafely(zipPath, payloadDir);
        }
        else if (release.LarpExe != null || (!keepLauncher && release.LauncherExe != null))
        {
            if (release.LarpExe != null)
            {
                var binDir = Path.Combine(payloadDir, "bin");
                Directory.CreateDirectory(binDir);
                var dest = Path.Combine(binDir, "larp.exe");
                await DownloadFileWithProgressAsync(
                    release.LarpExe.DownloadUrl,
                    dest,
                    release.LarpExe.Size,
                    pct => statusProgress.Report($"Downloading larp.exe ({pct}%)…"),
                    ct);
                VerifyHashIfPresent(dest, release.LarpExe.Name, expectedHashes);
            }
            if (!keepLauncher && release.LauncherExe != null)
            {
                var dest = Path.Combine(payloadDir, "CnfLauncher.exe");
                await DownloadFileWithProgressAsync(
                    release.LauncherExe.DownloadUrl,
                    dest,
                    release.LauncherExe.Size,
                    pct => statusProgress.Report($"Downloading CnfLauncher.exe ({pct}%)…"),
                    ct);
                VerifyHashIfPresent(dest, release.LauncherExe.Name, expectedHashes);
            }
        }
        else
        {
            throw new InvalidOperationException("No downloadable update files were found on this GitHub release.");
        }

        statusProgress.Report($"Applying {release.TagName} and restarting launcher…");
        LaunchApplyScript(stagingRoot, payloadDir, cnfRoot, release.TagName, keepLauncher);
    }

    private static async Task DownloadFileWithProgressAsync(
        string url,
        string destinationPath,
        long knownSize,
        Action<int> onPercent,
        CancellationToken ct)
    {
        using var dlClient = new HttpClient { Timeout = TimeSpan.FromMinutes(10) };
        dlClient.DefaultRequestHeaders.UserAgent.ParseAdd($"CNF-KittyGasm-Launcher/{LauncherVersion}");

        using var resp = await dlClient.GetAsync(url, HttpCompletionOption.ResponseHeadersRead, ct);
        resp.EnsureSuccessStatusCode();

        var total = resp.Content.Headers.ContentLength ?? knownSize;
        await using var input = await resp.Content.ReadAsStreamAsync(ct);
        await using var output = File.Create(destinationPath);

        var buffer = new byte[81920];
        long readTotal = 0;
        int lastPct = -1;
        int n;
        while ((n = await input.ReadAsync(buffer, ct)) > 0)
        {
            await output.WriteAsync(buffer.AsMemory(0, n), ct);
            readTotal += n;
            if (total > 0)
            {
                var pct = (int)Math.Clamp(readTotal * 100 / total, 0, 100);
                if (pct != lastPct)
                {
                    lastPct = pct;
                    onPercent(pct);
                }
            }
        }
        onPercent(100);
    }

    private static Dictionary<string, string> ParseSha256Sums(string text)
    {
        var map = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        foreach (var raw in text.Split('\n'))
        {
            var line = raw.Trim();
            if (line.Length < 66) continue;
            var parts = Regex.Split(line, @"\s+");
            if (parts.Length >= 2 && parts[0].Length == 64)
            {
                var file = Path.GetFileName(parts[1].TrimStart('*'));
                map[file] = parts[0].ToUpperInvariant();
            }
        }
        return map;
    }

    private static void VerifyHashIfPresent(string filePath, string assetName, Dictionary<string, string>? expectedHashes)
    {
        if (expectedHashes == null || !expectedHashes.TryGetValue(assetName, out var expected))
            return;

        using var sha = SHA256.Create();
        using var fs = File.OpenRead(filePath);
        var actual = Convert.ToHexString(sha.ComputeHash(fs)).ToUpperInvariant();
        if (!string.Equals(actual, expected, StringComparison.OrdinalIgnoreCase))
        {
            throw new InvalidOperationException(
                $"SHA-256 verification failed for {assetName}.\nExpected: {expected}\nActual:   {actual}");
        }
    }

    private static void ExtractZipSafely(string zipPath, string destinationDir)
    {
        var fullDest = Path.GetFullPath(destinationDir);
        if (!fullDest.EndsWith(Path.DirectorySeparatorChar))
            fullDest += Path.DirectorySeparatorChar;

        using var archive = ZipFile.OpenRead(zipPath);
        foreach (var entry in archive.Entries)
        {
            if (string.IsNullOrEmpty(entry.Name)) continue;
            var target = Path.GetFullPath(Path.Combine(destinationDir, entry.FullName));
            if (!target.StartsWith(fullDest, StringComparison.OrdinalIgnoreCase))
                throw new InvalidOperationException($"Unsafe archive entry: {entry.FullName}");

            var parent = Path.GetDirectoryName(target);
            if (!string.IsNullOrEmpty(parent))
                Directory.CreateDirectory(parent);
            entry.ExtractToFile(target, overwrite: true);
        }
    }

    private static void LaunchApplyScript(string stagingRoot, string payloadDir, string cnfRoot, string tagName, bool keepLauncher = false)
    {
        var pid = Environment.ProcessId;
        var currentExe = Environment.ProcessPath ?? Path.Combine(cnfRoot, "CnfLauncher.exe");
        var relaunchExe = Path.Combine(cnfRoot, "CnfLauncher.exe");
        var scriptPath = Path.Combine(stagingRoot, "apply-update.ps1");

        static string Esc(string s) => s.Replace("'", "''");
        var keepLauncherLit = keepLauncher ? "$true" : "$false";

        var script = $@"
$ErrorActionPreference = 'Stop'
$launcherPid = {pid}
$payload = '{Esc(payloadDir)}'
$target  = '{Esc(cnfRoot)}'
$relaunch = '{Esc(relaunchExe)}'
$fallbackExe = '{Esc(currentExe)}'
$staging = '{Esc(stagingRoot)}'
$tag = '{Esc(tagName)}'
$keepLauncher = {keepLauncherLit}
$logDir = Join-Path $target 'logs'
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
$log = Join-Path $logDir 'update.log'
$failed = Join-Path $logDir 'update-failed.txt'
function Write-Log($m) {{ Add-Content -LiteralPath $log -Value ((Get-Date -Format 'yyyy-MM-dd HH:mm:ss') + '  ' + $m) -Encoding UTF8 }}

# Copies one file, retrying for up to 30 s while it is locked (the old launcher or the game still closing).
function Copy-Retry($src, $dst) {{
    for ($i = 1; ; $i++) {{
        try {{ Copy-Item -LiteralPath $src -Destination $dst -Force; Write-Log ('copied ' + $dst); return }}
        catch {{
            if ($i -ge 60) {{ throw ('could not replace ' + $dst + ': ' + $_.Exception.Message) }}
            if ($i -eq 1) {{ Write-Log ('waiting for ' + $dst + ': ' + $_.Exception.Message) }}
            Start-Sleep -Milliseconds 500
        }}
    }}
}}

$ok = $false
try {{
    Write-Log ('switching ' + $target + ' to ' + $tag + ' (keepLauncher=' + $keepLauncher + ')')
    Remove-Item -LiteralPath $failed -Force -ErrorAction SilentlyContinue

    # Wait up to 60 s for CnfLauncher.exe, and a game started from this folder, to exit.
    for ($i = 0; $i -lt 240; $i++) {{
        $busy = @(Get-Process -Id $launcherPid -ErrorAction SilentlyContinue) +
                @(Get-Process -Name larp -ErrorAction SilentlyContinue | Where-Object {{ $_.Path -and $_.Path.StartsWith($target, [StringComparison]::OrdinalIgnoreCase) }})
        if ($busy.Count -eq 0) {{ break }}
        if ($i -eq 0) {{ Write-Log 'waiting for the launcher and the game to close' }}
        Start-Sleep -Milliseconds 250
    }}

    New-Item -ItemType Directory -Force -Path (Join-Path $target 'bin') | Out-Null

    # bin\larp.exe
    $srcLarp = Join-Path $payload 'bin\larp.exe'
    if (Test-Path $srcLarp) {{ Copy-Retry $srcLarp (Join-Path $target 'bin\larp.exe') }}

    # bin\shader-replace\*: clean replace so reverting never leaves incompatible newer shaders behind
    $srcShaders = Join-Path $payload 'bin\shader-replace'
    if (Test-Path $srcShaders) {{
        $dstShaders = Join-Path $target 'bin\shader-replace'
        if (Test-Path $dstShaders) {{ Remove-Item -LiteralPath $dstShaders -Recurse -Force }}
        New-Item -ItemType Directory -Force -Path $dstShaders | Out-Null
        Copy-Item -Path (Join-Path $srcShaders '*') -Destination $dstShaders -Recurse -Force
        Write-Log 'replaced bin\shader-replace cleanly'
    }}

    # bin\launch.ps1 ONLY if missing, so the player's saved launcher settings stay intact
    $srcLaunch = Join-Path $payload 'bin\launch.ps1'
    $dstLaunch = Join-Path $target 'bin\launch.ps1'
    if ((Test-Path $srcLaunch) -and -not (Test-Path $dstLaunch)) {{ Copy-Retry $srcLaunch $dstLaunch }}

    # CnfLauncher.exe (unless keepLauncher), LICENSE, START-HERE.txt, then BUILD.txt last
    $rootFiles = if ($keepLauncher) {{ @('LICENSE', 'START-HERE.txt', 'BUILD.txt') }} else {{ @('CnfLauncher.exe', 'LICENSE', 'START-HERE.txt', 'BUILD.txt') }}
    foreach ($f in $rootFiles) {{
        $src = Join-Path $payload $f
        if (Test-Path $src) {{ Copy-Retry $src (Join-Path $target $f) }}
    }}

    # BUILD.txt from larp.exe's hash if the update had none
    if (-not (Test-Path (Join-Path $payload 'BUILD.txt'))) {{
        $larp = Join-Path $target 'bin\larp.exe'
        if (Test-Path $larp) {{
            $h = (Get-FileHash -LiteralPath $larp -Algorithm SHA256).Hash
            Set-Content -LiteralPath (Join-Path $target 'BUILD.txt') -Value ($tag + ' - bin\larp.exe SHA-256 ' + $h) -Encoding UTF8
        }}
    }}
    $ok = $true
    Write-Log ('done: ' + $tag + ' installed')
}}
catch {{
    $msg = $_.Exception.Message
    try {{ Write-Log ('FAILED: ' + $msg) }} catch {{ }}
    try {{ Set-Content -LiteralPath $failed -Value ($tag + '|' + $msg) -Encoding UTF8 }} catch {{ }}
}}

# Reopen the launcher, updated or not (a failed update says so when it opens)
try {{
    $exeToRun = if (Test-Path $relaunch) {{ $relaunch }} else {{ $fallbackExe }}
    if (Test-Path $exeToRun) {{ Start-Process -FilePath $exeToRun -WorkingDirectory $target }}
}} catch {{ try {{ Write-Log ('could not reopen the launcher: ' + $_.Exception.Message) }} catch {{ }} }}

Start-Sleep -Seconds 2
Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
";

        File.WriteAllText(scriptPath, script, new UTF8Encoding(false));

        var psi = new ProcessStartInfo
        {
            FileName = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.System),
                @"WindowsPowerShell\v1.0\powershell.exe"),
            Arguments = $"-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{scriptPath}\"",
            UseShellExecute = false,
            CreateNoWindow = true,
            WorkingDirectory = Path.GetTempPath()
        };
        Process.Start(psi);
    }
}
