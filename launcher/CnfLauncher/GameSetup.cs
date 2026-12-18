using System.IO;
using System.Text;
using System.Text.RegularExpressions;

namespace CnfLauncher;

/// <summary>The game folder and executable the launcher starts.</summary>
internal sealed record GamePaths(string GameDir, string GameExe);

/// <summary>
/// Reads, checks and saves where the user's game lives.
///   - game_dir -> options.ini (what bin\launch.ps1 and configure.cmd read)
///   - game_exe -> launcher.ini (launcher-owned; passed to launch.ps1 as -GameExe)
/// </summary>
internal static class GameSetup
{
    public const string DefaultExeName = "game_scarlett_master.exe";

    private static string OptionsIni => Path.Combine(MainWindow.CnfRoot, "options.ini");
    private static string LauncherIni => Path.Combine(MainWindow.CnfRoot, "launcher.ini");
    private static string LaunchPs1 => Path.Combine(MainWindow.CnfRoot, "bin", "launch.ps1");

    private const string PatchMarker = "# CnfLauncher: -GameExe picks the game executable";

    /// <summary>The files every install needs beside the launcher; launch.ps1 cannot start the game without them.</summary>
    public static readonly string[] RequiredInstallFiles =
    {
        @"bin\launch.ps1", @"bin\options.ps1", @"bin\libraries.ps1", @"bin\larp.exe"
    };

    /// <summary>Required install files that are not in the launcher's install folder.</summary>
    public static List<string> MissingInstallFiles() =>
        RequiredInstallFiles.Where(f => !File.Exists(Path.Combine(MainWindow.CnfRoot, f))).ToList();

    public static GamePaths Load()
    {
        var dir = ReadKey(OptionsIni, "game_dir") ?? "";
        var exe = ReadKey(LauncherIni, "game_exe") ?? "";
        if (exe.Length == 0 && dir.Length > 0)
            exe = Path.Combine(dir, DefaultExeName);
        return new GamePaths(dir, exe);
    }

    public static bool IsReady(GamePaths p) => FolderError(p.GameDir) == null && ExeError(p.GameExe) == null;

    public static string Clean(string? raw) => (raw ?? "").Trim().Trim('"').Trim();

    public static string? FolderError(string dir)
    {
        if (dir.Length == 0) return "Choose the game folder.";
        if (!Path.IsPathFullyQualified(dir)) return "Use a full folder path (for example D:\\Games\\GTA VI).";
        if (!Directory.Exists(dir)) return "That game folder does not exist.";
        return null;
    }

    public static string? ExeError(string exe)
    {
        if (exe.Length == 0) return "Choose the game executable.";
        if (!Path.IsPathFullyQualified(exe)) return "Use a full path to the game executable.";
        if (!exe.EndsWith(".exe", StringComparison.OrdinalIgnoreCase)) return "The game executable must be an .exe file.";
        if (!File.Exists(exe)) return "That game executable does not exist.";
        return null;
    }

    /// <summary>True when the exe sits directly in the game folder (the game reads its data from beside the exe).</summary>
    public static bool ExeIsInFolder(GamePaths p)
    {
        try
        {
            var exeDir = Path.GetDirectoryName(Path.GetFullPath(p.GameExe)) ?? "";
            return string.Equals(TrimSep(exeDir), TrimSep(Path.GetFullPath(p.GameDir)), StringComparison.OrdinalIgnoreCase);
        }
        catch
        {
            return false;
        }
    }

    private static bool IsDefaultExe(GamePaths p)
    {
        try
        {
            return string.Equals(
                Path.GetFullPath(p.GameExe),
                Path.GetFullPath(Path.Combine(p.GameDir, DefaultExeName)),
                StringComparison.OrdinalIgnoreCase);
        }
        catch
        {
            return false;
        }
    }

    /// <summary>Saves both paths. Throws with a readable message when they cannot be used.</summary>
    public static void Save(GamePaths p)
    {
        var problem = FolderError(p.GameDir) ?? ExeError(p.GameExe);
        if (problem != null) throw new InvalidOperationException(problem);

        if (!IsDefaultExe(p) && File.Exists(LaunchPs1) && !EnsureLaunchScriptSupportsGameExe())
        {
            throw new InvalidOperationException(
                "This install's bin\\launch.ps1 can only start " + DefaultExeName +
                " from the game folder. Pick the folder that contains it, or update KittyGasm-More Orgasmic.");
        }

        Directory.CreateDirectory(MainWindow.CnfRoot);
        var utf8 = new UTF8Encoding(false);

        // options.ini: replace only the game_dir line, keep everything else untouched.
        var options = File.Exists(OptionsIni) ? File.ReadAllText(OptionsIni) : NewOptionsIni();
        WriteAtomic(OptionsIni, SetKey(options, "game_dir", TrimSep(p.GameDir)), utf8);

        var launcher = File.Exists(LauncherIni) ? File.ReadAllText(LauncherIni) : "; CnfLauncher settings\r\n";
        WriteAtomic(LauncherIni, SetKey(launcher, "game_exe", p.GameExe), utf8);
    }

    /// <summary>
    /// Makes bin\launch.ps1 accept -GameExe (the launcher already rewrites this file's settings at each Play,
    /// and an update can bring back the stock copy, so this is re-checked before every launch).
    /// Returns true when the script supports -GameExe afterwards.
    /// </summary>
    public static bool EnsureLaunchScriptSupportsGameExe()
    {
        if (!File.Exists(LaunchPs1)) return false;
        var text = File.ReadAllText(LaunchPs1);
        if (text.Contains(PatchMarker, StringComparison.Ordinal)) return true;

        var param = new Regex(@"^param\(\s*\[switch\]\$Intro,\s*\[switch\]\$SeriesS(?<prepare>,\s*\[switch\]\$Prepare)?\s*\)", RegexOptions.Multiline);
        const string dirCheck = "if (-not $opt['game_dir']) {";
        const string title = "$title = Join-Path $opt['game_dir'] 'game_scarlett_master.exe'";
        if (!param.IsMatch(text) || !text.Contains(dirCheck, StringComparison.Ordinal) || !text.Contains(title, StringComparison.Ordinal))
            return false;

        var nl = text.Contains("\r\n", StringComparison.Ordinal) ? "\r\n" : "\n";
        text = param.Replace(text, m => "param([switch]$Intro, [switch]$SeriesS"
            + (m.Groups["prepare"].Success ? ", [switch]$Prepare" : "") + ", [string]$GameExe)" + nl + PatchMarker, 1);
        text = text.Replace(dirCheck, "if (-not $GameExe -and -not $opt['game_dir']) {");
        text = text.Replace(title, "$title = if ($GameExe) { $GameExe } else { Join-Path $opt['game_dir'] 'game_scarlett_master.exe' }");

        try
        {
            WriteAtomic(LaunchPs1, text, new UTF8Encoding(false));
            return true;
        }
        catch
        {
            return false;
        }
    }

    // --- ini helpers (paths may contain ';' or '#', so values are read raw) ---

    private static string NewOptionsIni() =>
        "game_dir = \r\nframe_rate = default\r\nresolution = default\r\nstream_budget = default\r\n";

    private static string? ReadKey(string path, string key)
    {
        if (!File.Exists(path)) return null;
        foreach (var raw in File.ReadAllLines(path))
        {
            var t = raw.Trim();
            if (t.Length == 0 || t[0] is ';' or '#' or '[') continue;
            var eq = t.IndexOf('=');
            if (eq > 0 && string.Equals(t[..eq].Trim(), key, StringComparison.OrdinalIgnoreCase))
                return Clean(t[(eq + 1)..]);
        }
        return null;
    }

    private static string SetKey(string text, string key, string value)
    {
        var nl = text.Contains("\r\n", StringComparison.Ordinal) || text.Length == 0 ? "\r\n" : "\n";
        var lines = text.Replace("\r\n", "\n").Split('\n').ToList();
        var line = $"{key} = {value}";
        for (int i = 0; i < lines.Count; i++)
        {
            var t = lines[i].Trim();
            if (t.Length == 0 || t[0] is ';' or '#' or '[') continue;
            var eq = t.IndexOf('=');
            if (eq > 0 && string.Equals(t[..eq].Trim(), key, StringComparison.OrdinalIgnoreCase))
            {
                lines[i] = line;
                return string.Join(nl, lines);
            }
        }
        // Not there yet: put it first, before any [section], so flat readers see it.
        var at = lines.FindIndex(l => l.TrimStart().StartsWith('['));
        lines.Insert(at < 0 ? (lines.Count > 0 && lines[^1].Length == 0 ? lines.Count - 1 : lines.Count) : at, line);
        return string.Join(nl, lines);
    }

    private static void WriteAtomic(string path, string text, Encoding enc)
    {
        var tmp = path + ".new";
        File.WriteAllText(tmp, text, enc);
        File.Move(tmp, path, overwrite: true);
    }

    private static string TrimSep(string p) =>
        p.Length > 3 ? p.TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar) : p;
}
