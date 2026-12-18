using System.Diagnostics;
using System.IO;
using System.Text;
using System.Text.RegularExpressions;

namespace CnfLauncher;

internal sealed record BugReportContext(
    string CnfRoot,
    string BuildVersion,
    string ConsoleProfile,
    string Resolution,
    string Upscaler,
    string FrameGen,
    int? ExitCode);

internal sealed record BugReportResult(string? ZipPath, string IssueUrl);

internal static class BugReporter
{
    private static readonly string NewIssueBaseUrl =
        $"https://github.com/{Updater.RepoOwner}/{Updater.RepoName}/issues/new";

    public static async Task<BugReportResult> PrepareReportAsync(BugReportContext ctx, CancellationToken ct = default)
    {
        var zipPath = await RunZipLogsAsync(ctx.CnfRoot, ct);
        var gpuName = ReadGpuNameFromLog(ctx.CnfRoot);
        var excerpt = ReadSanitizedErrorExcerpt(ctx.CnfRoot);
        var url = BuildIssueUrl(ctx, gpuName, excerpt, zipPath);
        return new BugReportResult(zipPath, url);
    }

    public static void OpenReportInBrowserAndExplorer(BugReportResult result)
    {
        if (!string.IsNullOrEmpty(result.ZipPath) && File.Exists(result.ZipPath))
        {
            Process.Start(new ProcessStartInfo("explorer.exe", $"/select,\"{result.ZipPath}\"")
            {
                UseShellExecute = true
            });
        }
        Process.Start(new ProcessStartInfo(result.IssueUrl) { UseShellExecute = true });
    }

    public static int? TryReadTitleExitCode(string playLogPath)
    {
        try
        {
            if (!File.Exists(playLogPath)) return null;
            var lines = ReadTailLines(playLogPath, 40);
            for (int i = lines.Count - 1; i >= 0; i--)
            {
                var m = Regex.Match(lines[i], @"title exited with\s+(-?\d+)", RegexOptions.IgnoreCase);
                if (m.Success && int.TryParse(m.Groups[1].Value, out var code))
                    return code;
            }
        }
        catch { }
        return null;
    }

    public static string FormatExitCode(int code) => $"{code} (0x{unchecked((uint)code):X8})";

    private static async Task<string?> RunZipLogsAsync(string cnfRoot, CancellationToken ct)
    {
        var larpExe = Path.Combine(cnfRoot, "bin", "larp.exe");
        var logsDir = Path.Combine(cnfRoot, "logs");
        if (!File.Exists(larpExe)) return FindLatestZip(logsDir);

        try
        {
            var psi = new ProcessStartInfo
            {
                FileName = larpExe,
                Arguments = "zip-logs",
                WorkingDirectory = cnfRoot,
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardOutput = true,
                RedirectStandardError = true
            };
            using var proc = Process.Start(psi);
            if (proc != null)
            {
                using var timeoutCts = CancellationTokenSource.CreateLinkedTokenSource(ct);
                timeoutCts.CancelAfter(TimeSpan.FromSeconds(15));
                try { await proc.WaitForExitAsync(timeoutCts.Token); } catch { }
            }
        }
        catch { }

        return FindLatestZip(logsDir);
    }

    private static string? FindLatestZip(string logsDir)
    {
        try
        {
            if (!Directory.Exists(logsDir)) return null;
            return Directory.GetFiles(logsDir, "larp-logs-*.zip")
                .OrderByDescending(File.GetLastWriteTimeUtc)
                .FirstOrDefault();
        }
        catch
        {
            return null;
        }
    }

    private static string ReadGpuNameFromLog(string cnfRoot)
    {
        try
        {
            var errPath = Path.Combine(cnfRoot, "logs", "play.log.err");
            if (!File.Exists(errPath)) return "Unknown";
            using var fs = new FileStream(errPath, FileMode.Open, FileAccess.Read, FileShare.ReadWrite);
            using var sr = new StreamReader(fs);
            for (int i = 0; i < 80 && !sr.EndOfStream; i++)
            {
                var line = StripAnsi(sr.ReadLine() ?? "");
                var m = Regex.Match(line, @"host adapter:.*?name=([^\r\n]+?)\s+vendor=", RegexOptions.IgnoreCase);
                if (m.Success) return m.Groups[1].Value.Trim();
            }
        }
        catch { }
        return "Unknown";
    }

    private static string ReadSanitizedErrorExcerpt(string cnfRoot)
    {
        try
        {
            var errPath = Path.Combine(cnfRoot, "logs", "play.log.err");
            if (!File.Exists(errPath)) return "";
            var tail = ReadTailLines(errPath, 200);
            var hits = new List<string>();
            foreach (var raw in tail)
            {
                var line = StripAnsi(raw).Trim();
                if (line.Length == 0) continue;
                if (line.Contains(" ERROR ", StringComparison.Ordinal) ||
                    line.Contains(" WARN ", StringComparison.Ordinal) ||
                    line.Contains("panic", StringComparison.OrdinalIgnoreCase) ||
                    line.Contains("removed", StringComparison.OrdinalIgnoreCase) ||
                    line.Contains("0x887A", StringComparison.OrdinalIgnoreCase) ||
                    line.Contains("DRED", StringComparison.OrdinalIgnoreCase))
                {
                    var clean = SanitizePii(line);
                    if (clean.Length > 180) clean = clean[..180] + "...";
                    hits.Add(clean);
                }
            }
            if (hits.Count > 8) hits = hits.Skip(hits.Count - 8).ToList();
            return string.Join("\n", hits);
        }
        catch
        {
            return "";
        }
    }

    internal static string SanitizePii(string text)
    {
        var userProfile = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        if (!string.IsNullOrEmpty(userProfile))
            text = text.Replace(userProfile, "<USER_HOME>", StringComparison.OrdinalIgnoreCase);

        var userName = Environment.UserName;
        if (!string.IsNullOrEmpty(userName) && userName.Length >= 3)
        {
            text = Regex.Replace(
                text,
                @"(?i)([A-Za-z]:\\Users\\)[^\\/\s""']+",
                "$1<USER>");
            text = Regex.Replace(
                text,
                @"(?i)(/home/)[^/\s""']+",
                "$1<USER>");
        }
        return text;
    }

    private static string StripAnsi(string s) =>
        Regex.Replace(s, @"\x1B\[[0-9;]*[A-Za-z]", "");

    private static List<string> ReadTailLines(string path, int maxLines)
    {
        var queue = new Queue<string>(maxLines + 1);
        using var fs = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite);
        using var sr = new StreamReader(fs);
        while (!sr.EndOfStream)
        {
            var line = sr.ReadLine();
            if (line == null) break;
            if (queue.Count == maxLines) queue.Dequeue();
            queue.Enqueue(line);
        }
        return queue.ToList();
    }

    private static string BuildIssueUrl(BugReportContext ctx, string gpuName, string excerpt, string? zipPath)
    {
        var title = ctx.ExitCode is int c && c != 0
            ? $"[Bug] Crash / exit {FormatExitCode(c)} on {ctx.BuildVersion} ({gpuName})"
            : $"[Bug] Issue on {ctx.BuildVersion} ({gpuName})";

        var sb = new StringBuilder();
        sb.AppendLine("## Environment");
        sb.AppendLine($"- **KittyGasm-More Orgasmic:** `{ctx.BuildVersion}`");
        sb.AppendLine($"- **GPU:** `{gpuName}`");
        sb.AppendLine($"- **OS:** `{Environment.OSVersion}`");
        sb.AppendLine($"- **Profile / Output:** `{ctx.ConsoleProfile}` | `{ctx.Resolution}` | `{ctx.Upscaler}` | FG: `{ctx.FrameGen}`");
        if (ctx.ExitCode is int ec && ec != 0)
            sb.AppendLine($"- **Exit Code:** `{FormatExitCode(ec)}`");

        sb.AppendLine();
        sb.AppendLine("## What happened?");
        sb.AppendLine("<!-- Describe what you were doing right before the crash or bug. -->");
        sb.AppendLine();

        if (!string.IsNullOrEmpty(excerpt))
        {
            sb.AppendLine("## Recent Warnings / Errors (auto-redacted)");
            sb.AppendLine("```text");
            sb.AppendLine(excerpt);
            sb.AppendLine("```");
            sb.AppendLine();
        }

        sb.AppendLine("## Log Archive");
        if (!string.IsNullOrEmpty(zipPath))
            sb.AppendLine($"<!-- Drag and drop `{Path.GetFileName(zipPath)}` here after reviewing it. -->");
        else
            sb.AppendLine("<!-- Run `bin\\larp.exe zip-logs` and drag-and-drop the zip here after reviewing it. -->");

        var body = sb.ToString();
        if (body.Length > 2400) body = body[..2400] + "\n...\n";

        return $"{NewIssueBaseUrl}?title={Uri.EscapeDataString(title)}&body={Uri.EscapeDataString(body)}";
    }
}
