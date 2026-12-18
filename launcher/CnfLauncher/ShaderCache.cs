using System.Diagnostics;
using System.IO;

namespace CnfLauncher;

/// <summary>
/// The translated-shader cache (cache\shaders): its size, and clearing it by hand for troubleshooting.
/// larp itself removes the translations no run asks for (old builds, other settings) a few minutes into every
/// session (LARP_SHADER_CACHE_PRUNE); clearing everything is only for a cache suspected of being broken, and
/// makes the next start translate every shader again (about 8 minutes at the menu).
/// </summary>
internal static class ShaderCache
{
    internal static string Dir(string root) => Path.Combine(root, "cache", "shaders");

    /// <summary>Files and bytes under <paramref name="dir"/>; (0, 0) when it does not exist.</summary>
    internal static (long Files, long Bytes) Measure(string dir)
    {
        long files = 0, bytes = 0;
        if (!Directory.Exists(dir)) return (0, 0);
        var options = new EnumerationOptions { RecurseSubdirectories = true, IgnoreInaccessible = true, AttributesToSkip = 0 };
        foreach (var file in new DirectoryInfo(dir).EnumerateFiles("*", options))
        {
            files++;
            try { bytes += file.Length; } catch (IOException) { }
        }
        return (files, bytes);
    }

    /// <summary>Whether a larp.exe is running; one that cannot be looked into counts as running.</summary>
    internal static bool GameRunning()
    {
        foreach (var p in Process.GetProcessesByName("larp"))
        {
            using (p)
            {
                if (!p.HasExited) return true;
            }
        }
        return false;
    }

    /// <summary>
    /// Removes the whole cache. The folder is first renamed aside (one step, so a game started meanwhile finds an
    /// empty cache, never half of one), then deleted file by file, reporting the files removed so far. A leftover
    /// aside folder from an earlier clear that was cut short is deleted too. Returns the files and bytes removed;
    /// files that could not be removed are left (the next clear takes them).
    /// </summary>
    internal static (long Files, long Bytes) Clear(string dir, IProgress<long>? progress = null)
    {
        var parent = Path.GetDirectoryName(dir.TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar))!;
        var name = Path.GetFileName(dir.TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar));
        if (Directory.Exists(dir))
        {
            var aside = Path.Combine(parent, $"{name}-clearing-{DateTime.UtcNow:yyyyMMddHHmmss}");
            try { Directory.Move(dir, aside); }
            catch (IOException) { /* in use: delete in place below */ }
            catch (UnauthorizedAccessException) { }
        }
        long files = 0, bytes = 0;
        var targets = new List<string>();
        if (Directory.Exists(parent))
            targets.AddRange(Directory.GetDirectories(parent, $"{name}-clearing-*"));
        if (Directory.Exists(dir)) targets.Add(dir);
        var options = new EnumerationOptions { RecurseSubdirectories = true, IgnoreInaccessible = true, AttributesToSkip = 0 };
        foreach (var target in targets)
        {
            foreach (var file in new DirectoryInfo(target).EnumerateFiles("*", options))
            {
                try
                {
                    var length = file.Length;
                    if (file.IsReadOnly) file.IsReadOnly = false;
                    file.Delete();
                    files++;
                    bytes += length;
                    if (files % 2000 == 0) progress?.Report(files);
                }
                catch (IOException) { }
                catch (UnauthorizedAccessException) { }
            }
            // The empty folders; the live cache folder itself stays (larp makes it again anyway).
            try
            {
                if (target == dir)
                {
                    foreach (var sub in Directory.GetDirectories(dir))
                        try { Directory.Delete(sub, recursive: true); } catch (IOException) { } catch (UnauthorizedAccessException) { }
                }
                else
                {
                    Directory.Delete(target, recursive: true);
                }
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
        progress?.Report(files);
        return (files, bytes);
    }

    internal static string Size(long bytes) => bytes >= 1L << 30
        ? $"{bytes / (double)(1L << 30):0.0} GB"
        : $"{bytes / (double)(1L << 20):0} MB";
}
