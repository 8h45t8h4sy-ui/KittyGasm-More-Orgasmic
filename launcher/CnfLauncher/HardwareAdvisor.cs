using System.IO;
using System.Numerics;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using Microsoft.Win32;

namespace CnfLauncher;

internal enum GpuVendor
{
    Unknown,
    Amd,
    Nvidia,
    Intel
}

internal enum AmdArch
{
    None,
    Rdna2,
    Rdna3,
    Rdna4
}

internal enum GpuTier
{
    Low,
    Entry,
    Mid,
    High,
    Ultra
}

internal sealed class HardwareProfile
{
    public string CpuName { get; init; } = "Unknown CPU";
    public int PhysicalCores { get; init; }
    public int LogicalCores { get; init; }
    public int PCores { get; init; }
    public int ECores { get; init; }
    public int L3DomainCount { get; init; } = 1;
    public bool HasAsymmetricL3 { get; init; }
    public bool IsX3d => HasAsymmetricL3 || Regex.IsMatch(CpuName ?? "", @"\b\d{4}X3D\b", RegexOptions.IgnoreCase);
    public bool IsSymmetricMultiCcd => ECores == 0 && L3DomainCount >= 2 && !HasAsymmetricL3 && PhysicalCores >= 16;
    public double RamGiB { get; init; }

    public string GpuName { get; init; } = "Unknown GPU";
    public GpuVendor Vendor { get; init; } = GpuVendor.Unknown;
    public uint DeviceId { get; init; }
    public AmdArch AmdGeneration { get; init; } = AmdArch.None;
    public double VramGiB { get; init; }
    public bool SupportsFsr4 { get; init; }
    public GpuTier Tier { get; init; } = GpuTier.Mid;
    public bool HasHybridGraphics { get; init; }

    public int DisplayWidth { get; init; } = 1920;
    public int DisplayHeight { get; init; } = 1080;
    public int DisplayRefreshHz { get; init; } = 60;
    public int DisplayScalePercent { get; init; } = 100;
    public bool IsUltrawide => DisplayHeight > 0 && ((double)DisplayWidth / DisplayHeight) >= 2.05;
    public bool Is4K => DisplayWidth >= 3840 && DisplayHeight >= 2160;

    public string ShortGpuLabel()
    {
        var g = GpuName
            .Replace("AMD Radeon ", "", StringComparison.OrdinalIgnoreCase)
            .Replace("NVIDIA GeForce ", "", StringComparison.OrdinalIgnoreCase)
            .Replace("Intel(R) ", "", StringComparison.OrdinalIgnoreCase)
            .Replace("(TM)", "", StringComparison.OrdinalIgnoreCase)
            .Replace("(R)", "", StringComparison.OrdinalIgnoreCase)
            .Trim();
        if (g.Length > 26) g = g[..26].TrimEnd();
        return VramGiB >= 1.0 ? $"{g} ({VramGiB:0} GB)" : g;
    }

    public string ShortCpuLabel()
    {
        var c = CpuName
            .Replace("13th Gen ", "", StringComparison.OrdinalIgnoreCase)
            .Replace("14th Gen ", "", StringComparison.OrdinalIgnoreCase)
            .Replace("12th Gen ", "", StringComparison.OrdinalIgnoreCase)
            .Replace("Intel(R) Core(TM) ", "Core ", StringComparison.OrdinalIgnoreCase)
            .Replace("AMD ", "", StringComparison.OrdinalIgnoreCase)
            .Replace("(TM)", "", StringComparison.OrdinalIgnoreCase)
            .Replace("(R)", "", StringComparison.OrdinalIgnoreCase)
            .Replace(" Processor", "", StringComparison.OrdinalIgnoreCase);
        c = Regex.Replace(c, @"\s+", " ").Trim();
        return c;
    }

    public string CoreTopologySummary()
    {
        if (PCores > 0 && ECores > 0)
            return $"{PhysicalCores}C/{LogicalCores}T ({PCores}P+{ECores}E)";
        if (PhysicalCores > 0)
        {
            var suffix = IsX3d ? (L3DomainCount >= 2 ? " [3D V-Cache Dual-CCD]" : " [3D V-Cache]")
                : (IsSymmetricMultiCcd ? $" [{L3DomainCount}-CCD]" : "");
            return $"{PhysicalCores}C/{LogicalCores}T{suffix}";
        }
        return $"{LogicalCores}T";
    }

    public string UpscalerFamilyLabel(bool hasDlssDll)
    {
        if (Vendor == GpuVendor.Nvidia && hasDlssDll) return "DLSS";
        if (Vendor == GpuVendor.Amd && SupportsFsr4) return "FSR 4";
        return "FSR 3.1";
    }

    public string SummaryBlock()
    {
        var sb = new StringBuilder();
        sb.AppendLine($"• GPU: {GpuName} ({VramGiB:0.#} GB VRAM)");
        sb.AppendLine($"• CPU: {ShortCpuLabel()} — {CoreTopologySummary()}");
        sb.AppendLine($"• RAM: {Math.Round(RamGiB):0} GB");
        var dispExtra = DisplayScalePercent > 100 ? $" ({DisplayScalePercent}% DPI)" : "";
        if (IsUltrawide) dispExtra += " [Ultrawide]";
        else if (Is4K) dispExtra += " [4K]";
        sb.AppendLine($"• Display: {DisplayWidth} × {DisplayHeight} @ {DisplayRefreshHz} Hz{dispExtra}");
        return sb.ToString().TrimEnd();
    }
}

/// <summary>
/// What the launcher sets from the PC's memory: a 16 GB or smaller system RAM trims the allocator's
/// purge delay (MIMALLOC_PURGE_DELAY, read by the allocator itself), and a card of 8 GB or less gets
/// a smaller streaming budget and texture detail one level down. larp-more-better sets more switches than these; the rest are not read by this
/// engine and are not written.
/// </summary>
internal static class MemoryTuning
{
    /// <summary>The most dedicated VRAM, in MiB, an "8 GB card" has.</summary>
    public const double EightGbCardMaxMiB = 8500;
    /// <summary>The most system RAM, in GiB, that gets the shorter purge delay.</summary>
    public const double SmallRamMaxGiB = 16.5;
    public const string DefaultKeepDrawn = "2343";
    public const string EightGbStreamBudget = "2000";
    public const string EightGbTextureDetail = "1 level down";

    public static bool IsEightGbCard(HardwareProfile? hw) => hw is { VramGiB: > 0 } && hw.VramGiB * 1024 <= EightGbCardMaxMiB;

    /// <summary>"10" (milliseconds) on a PC of 16 GB or less, else "" (the allocator's own).</summary>
    public static string MimallocPurgeDelay(HardwareProfile? hw) =>
        hw is { RamGiB: > 0 } && hw.RamGiB <= SmallRamMaxGiB ? "10" : "";
}

internal sealed class AutoConfigPreset
{
    public string DisplayMode { get; init; } = "borderless";
    /// <summary>The console target of the chosen profile: "series-x" or "series-s".</summary>
    public string ConsoleProfile { get; init; } = "series-x";
    /// <summary>The launcher profile the device table chose (<see cref="LauncherProfiles"/>), and its label.</summary>
    public string ProfileId { get; init; } = "series-x";
    public string ProfileLabel { get; init; } = "Series X (12–16 GB)";
    /// <summary>The upscaler family the GPU takes, "dlss" or "fsr".</summary>
    public string Family { get; init; } = "fsr";
    /// <summary>What the profile's "monitor" resolution means on this PC (the display's own recommendation).</summary>
    public string MonitorResolution { get; init; } = "2560x1440";
    public string Resolution { get; init; } = "2560x1440";
    public string FrameRate { get; init; } = "60";
    public string UpscalerTag { get; init; } = "fsr:quality";
    public string FrameGenTag { get; init; } = "off";
    public string WaterPreset { get; init; } = "default";
    public string StreamingPreset { get; init; } = "auto";
    public string PipelineThreads { get; init; } = "";
    public string CorePlacementTag { get; init; } = "default";
    public string AntiLagTag { get; init; } = "0";
    public bool SkipIntro { get; init; } = true;
    public string UpscalerFriendly { get; init; } = "FSR 3.1 Quality";
    public List<string> Notes { get; init; } = new();

    public string SummaryBlock()
    {
        var dispLabel = DisplayMode switch
        {
            "fullscreen" => "Exclusive Fullscreen",
            "windowed" => "Windowed",
            _ => "Borderless Fullscreen"
        };
        var sb = new StringBuilder();
        sb.AppendLine($"• Console Profile: {ProfileLabel} ({(ConsoleProfile == "series-x" ? "Xbox Series X" : "Xbox Series S")} target)");
        sb.AppendLine($"• Display & Resolution: {Resolution} ({dispLabel})");
        sb.AppendLine($"• Upscaler: {UpscalerFriendly}");
        sb.AppendLine($"• Frame Rate Cap: {FrameRate} FPS");
        sb.AppendLine($"• Frame Generation: {(FrameGenTag == "off" ? "Off" : "2x")}");
        sb.AppendLine($"• CPU Threads: Pipeline={(string.IsNullOrEmpty(PipelineThreads) ? "MAX BLAST" : PipelineThreads)}  |  Streaming={(StreamingPreset == "low" ? "Low (2)" : "Auto (CPU/4)")}  |  Placement={CorePlacementTag}");
        if (Notes.Count > 0)
        {
            sb.AppendLine();
            foreach (var n in Notes)
                sb.AppendLine($"Note: {n}");
        }
        return sb.ToString().TrimEnd();
    }
}

internal static class HardwareAdvisor
{
    public static bool HasDlssDll(string cnfRoot)
    {
        try
        {
            return File.Exists(Path.Combine(cnfRoot, "bin", "dlss", "nvngx_dlss.dll"));
        }
        catch
        {
            return false;
        }
    }

    public static HardwareProfile Detect()
    {
        var cpuName = ReadCpuName();
        var (physCores, logCores, pCores, eCores, l3Domains, asymL3) = DetectCpuTopology();
        var ramGiB = DetectRamGiB();
        var (gpuName, vendor, deviceId, vramGiB, hasHybrid) = DetectBestGpu();
        var (dispW, dispH, dispHz, dispScale) = DetectPrimaryDisplay();

        var amdGen = ClassifyAmdArch(vendor, gpuName, deviceId);
        var supportsFsr4 = AmdRunsFsr4(vendor, gpuName, amdGen);
        var tier = ClassifyGpuTier(vendor, gpuName, vramGiB, amdGen);

        return new HardwareProfile
        {
            CpuName = cpuName,
            PhysicalCores = physCores,
            LogicalCores = logCores,
            PCores = pCores,
            ECores = eCores,
            L3DomainCount = l3Domains,
            HasAsymmetricL3 = asymL3,
            RamGiB = ramGiB,
            GpuName = gpuName,
            Vendor = vendor,
            DeviceId = deviceId,
            AmdGeneration = amdGen,
            VramGiB = vramGiB,
            SupportsFsr4 = supportsFsr4,
            Tier = tier,
            HasHybridGraphics = hasHybrid,
            DisplayWidth = dispW,
            DisplayHeight = dispH,
            DisplayRefreshHz = dispHz,
            DisplayScalePercent = dispScale
        };
    }

    /// <summary>
    /// The device table: which of the five launcher profiles a PC gets. A card under 7.5 GB or a PC under
    /// 12 GB of RAM is Low-End; anything short of the Series X headroom (13.5 GB of VRAM and 22 GB of RAM,
    /// the limit that keeps the VRAM / water target crashes away) is Series S; above it, a High or Ultra
    /// card is PS5 Pro, and an Ultra card of 20 GB or more on a 4K display is Cinematic; the rest is Series X.
    /// </summary>
    public static string ChooseProfile(HardwareProfile hw)
    {
        if ((hw.VramGiB > 0 && hw.VramGiB < 7.5) || (hw.RamGiB > 0 && hw.RamGiB < 12.0)) return "low-end";
        if (!(hw.VramGiB >= 13.5 && hw.RamGiB >= 22.0)) return "series-s";
        if (hw.Tier == GpuTier.Ultra && hw.Is4K && hw.VramGiB >= 20.0) return "cinematic";
        if (hw.Tier is GpuTier.Ultra or GpuTier.High) return "ps5-pro";
        return "series-x";
    }

    public static AutoConfigPreset Recommend(HardwareProfile hw, bool hasDlssDll)
    {
        var notes = new List<string>();
        var unsupportedGpu = UnsupportedGpuReason(hw.Vendor, hw.GpuName);
        if (unsupportedGpu != null) notes.Add(unsupportedGpu);

        // 1. Console Profile: the device table picks the launcher profile; Series X needs >= ~14 GB VRAM and >= ~22 GB RAM
        var profile = LauncherProfiles.ById(ChooseProfile(hw))!;
        var useSeriesX = profile.Console == "series-x";
        var consoleProfile = profile.Console;
        if (!useSeriesX)
        {
            if (hw.VramGiB < 13.5)
                notes.Add($"Xbox Series S selected for {hw.VramGiB:0.#} GB VRAM to prevent VRAM/WaterTarget crashes.");
            else
                notes.Add($"Xbox Series S selected for {Math.Round(hw.RamGiB):0} GB system RAM headroom.");
        }

        // 2. Resolution & Display Mode matched to physical monitor + VRAM + GPU tier
        // Avoids 4K DPI/scaling bugs AND prevents setting a resolution bigger than the monitor.
        string resolution;
        string displayMode = "borderless";
        if (hw.Is4K)
        {
            if (useSeriesX && hw.Tier is GpuTier.Ultra or GpuTier.High)
            {
                // Native 4K output with upscaling fills the 4K panel 1:1 cleanly in Borderless without DPI/scaling bugs
                resolution = "3840x2160";
                displayMode = "borderless";
            }
            else if (hw.Tier >= GpuTier.Mid && hw.VramGiB >= 11.0)
            {
                resolution = "2560x1440";
                displayMode = "fullscreen";
                notes.Add("4K monitor + <16 GB VRAM: set 1440p Exclusive Fullscreen to fill your 4K screen cleanly while staying safe on VRAM.");
            }
            else
            {
                resolution = "1920x1080";
                displayMode = "fullscreen";
                notes.Add("4K monitor + 8 GB VRAM: set 1080p Exclusive Fullscreen for clean 2x integer scaling without 4K VRAM overhead.");
            }
        }
        else if (hw.IsUltrawide && hw.DisplayWidth >= 5120 && hw.DisplayHeight >= 1440 && useSeriesX && hw.Tier is GpuTier.Ultra or GpuTier.High)
        {
            resolution = "5120x1440";
            displayMode = "borderless";
        }
        else if (hw.IsUltrawide && hw.DisplayWidth >= 3440 && hw.DisplayHeight >= 1440 && useSeriesX && hw.Tier >= GpuTier.Mid)
        {
            resolution = "3440x1440";
            displayMode = "borderless";
        }
        else if (hw.DisplayHeight >= 1440 && hw.DisplayWidth >= 2560)
        {
            if (hw.Tier >= GpuTier.Mid)
            {
                resolution = "2560x1440";
                displayMode = "borderless";
            }
            else if (hw.Tier == GpuTier.Entry)
            {
                resolution = "1920x1080";
                displayMode = "fullscreen";
            }
            else
            {
                resolution = "1664x936";
                displayMode = "fullscreen";
            }
        }
        else if (hw.DisplayHeight >= 1080 && hw.DisplayWidth >= 1920)
        {
            resolution = hw.Tier == GpuTier.Low ? "1664x936" : "1920x1080";
            displayMode = resolution == "1920x1080" ? "borderless" : "fullscreen";
        }
        else
        {
            resolution = "1280x720";
            displayMode = "borderless";
        }

        if (hw.IsUltrawide)
        {
            if (resolution is "3440x1440" or "5120x1440")
                notes.Add($"Native ultrawide ({resolution}) enabled for your {hw.DisplayWidth}×{hw.DisplayHeight} display.");
            else
                notes.Add($"Ultrawide display ({hw.DisplayWidth}×{hw.DisplayHeight}) detected — using {resolution} for your GPU/VRAM tier (native 3440×1440 / 5120×1440 available in the Resolution dropdown).");
        }
        if (hw.DisplayScalePercent > 100 && hw.Is4K && resolution == "3840x2160")
            notes.Add($"Windows {hw.DisplayScalePercent}% DPI scaling detected on 4K display — matched native 3840×2160 output with upscaling.");

        // 3. Upscaler family & mode (architecture-aware across RDNA 2 / RDNA 3 / RDNA 4, NVIDIA, and Arc)
        var useDlss = hw.Vendor == GpuVendor.Nvidia && hasDlssDll;
        var familyPrefix = useDlss ? "dlss" : "fsr";
        var familyLabel = hw.UpscalerFamilyLabel(hasDlssDll);
        var amdGen = hw.AmdGeneration != AmdArch.None ? hw.AmdGeneration : ClassifyAmdArch(hw.Vendor, hw.GpuName, hw.DeviceId);
        var gpuPlain = PlainGpuName(hw.GpuName);

        string upMode;
        if (hw.Vendor == GpuVendor.Amd && amdGen == AmdArch.Rdna4)
        {
            // RX 9000 (RDNA 4): native FP8 FSR 4 + 3rd-gen RT. Ultra Quality (77%) at 1440p hits 50–60+ FPS.
            upMode = (hw.Tier, resolution) switch
            {
                (GpuTier.Ultra, "3840x2160" or "5120x1440") => "quality",
                (GpuTier.Ultra, "1920x1080") => "native",
                (GpuTier.Ultra, _) => "ultra quality",
                (GpuTier.High, "3840x2160" or "5120x1440") => "balanced",
                (GpuTier.High, "1920x1080") => "ultra quality",
                (GpuTier.High, _) => "quality",
                (GpuTier.Mid, "1920x1080") => "ultra quality",
                (GpuTier.Mid, "3440x1440") => "balanced",
                (GpuTier.Mid, _) => "quality",
                _ => "quality"
            };
        }
        else if (hw.Vendor == GpuVendor.Amd && amdGen == AmdArch.Rdna3)
        {
            // RX 7000 (RDNA 3): 2nd-gen RT (~0.5x RDNA 4 RT throughput) + WMMA FSR 4.
            // Never default 7900 XT/XTX to 100% Native AA with HW-RT enabled (causes ~25–30 FPS).
            var is7900Xtx = Regex.IsMatch(gpuPlain, @"\b7900\s*XTX\b", RegexOptions.IgnoreCase);
            var is7900Gre = Regex.IsMatch(gpuPlain, @"\b7900\s*GRE\b", RegexOptions.IgnoreCase);
            upMode = (hw.Tier, resolution) switch
            {
                (GpuTier.High, "3840x2160") => is7900Xtx ? "balanced" : "performance",
                (GpuTier.High, "5120x1440") => "balanced",
                (GpuTier.High, "1920x1080") => "ultra quality",
                (GpuTier.High, _) => "quality", // 7900 XTX / 7900 XT @ 1440p / 3440x1440 -> Quality (67%)
                (GpuTier.Mid, "3840x2160") => "performance",
                (GpuTier.Mid, "2560x1440") => is7900Gre ? "quality" : "balanced", // 7800 XT / 7700 XT @ 1440p -> Balanced (58%)
                (GpuTier.Mid, "3440x1440") => "balanced",
                (GpuTier.Mid, _) => "quality",
                (GpuTier.Entry, "2560x1440") => "performance", // e.g. 7600 XT 16GB @ 1440p
                _ => "quality"
            };
        }
        else if (hw.Vendor == GpuVendor.Amd && amdGen == AmdArch.Rdna2)
        {
            // RX 6000 (RDNA 2): 1st-gen RT + auto-selected native-speed FSR 3.1.6 in larp.
            upMode = (hw.Tier, resolution) switch
            {
                (_, "3840x2160" or "5120x1440") => "performance",
                (_, "2560x1440" or "3440x1440") => "balanced", // 6950/6900/6800/6700 XT @ 1440p -> Balanced (58%)
                _ => "quality" // 1080p -> Quality (67%)
            };
        }
        else
        {
            // NVIDIA / Intel Arc / unknown
            upMode = (hw.Tier, resolution) switch
            {
                (GpuTier.Ultra, "3840x2160" or "5120x1440") => "quality",
                (GpuTier.Ultra, "1920x1080") => "native",
                (GpuTier.Ultra, _) => "ultra quality",
                (GpuTier.High, "3840x2160") => "performance",
                (GpuTier.High, "5120x1440") => "balanced",
                (GpuTier.High, "1920x1080") => "ultra quality",
                (GpuTier.High, _) => "quality",
                (GpuTier.Mid, "1920x1080") => "ultra quality",
                (GpuTier.Mid, "3440x1440") => "balanced",
                (GpuTier.Mid, _) => "quality",
                (GpuTier.Entry, "2560x1440") => "balanced",
                (GpuTier.Entry, _) => "quality",
                _ => "balanced"
            };
        }

        var friendlyMode = upMode switch
        {
            "native" => hw.SupportsFsr4 && !useDlss ? "Native AA (100% + ML)" : "Native AA (100%)",
            "ultra quality" => "Ultra Quality (77%)",
            "quality" => "Quality (67%)",
            "balanced" => "Balanced (58%)",
            "performance" => "Performance (50%)",
            _ => upMode
        };

        // 4. Frame rate cap: the chosen profile sets it (30 FPS on the console-class profiles, 60 on PS5 Pro).
        // The 40 FPS step is avoided: the game-clock fast-forwards when real FPS exceeds 40.
        var frameRate = profile.FrameRate;

        // 5. Water defaults
        var waterPreset = "default";

        // 6. CPU-aware Streaming Workers, Pipeline Compile Threads, and Core Placement
        var effPhys = hw.PhysicalCores > 0 ? hw.PhysicalCores : Math.Max(2, hw.LogicalCores / 2);
        var streamingPreset = hw.LogicalCores <= 8 ? "low" : "auto";
        if (hw.LogicalCores <= 8)
            notes.Add($"Low streaming workers (2) selected for {hw.LogicalCores}-thread CPU to avoid frame/audio hitching.");

        string pipelineThreads;
        if (hw.RamGiB > 0 && hw.RamGiB < 15.5)
        {
            pipelineThreads = effPhys <= 6 ? "4" : "6";
            notes.Add($"Pipeline compile threads capped to {pipelineThreads} for {Math.Round(hw.RamGiB):0} GB RAM to keep peak shader-compile memory low.");
        }
        else
        {
            pipelineThreads = ""; // MAX BLAST (full burst across all logical threads, up to 32)
        }

        string corePlacementTag;
        if ((hw.PCores >= 8 && hw.ECores >= 4) || (hw.PCores >= 6 && hw.ECores >= 8))
        {
            corePlacementTag = "default"; // Async compute stays Off by default; the Async Compute slider can lend 25% E-cores (experimental)
            notes.Add($"Hybrid Intel CPU ({hw.PCores}P+{hw.ECores}E): lending 25% E-cores to game/async overflow while reserving remaining E-cores for DirectStorage.");
        }
        else
        {
            corePlacementTag = "default";
            if (hw.IsX3d && hw.L3DomainCount >= 2)
                notes.Add("Dual-CCD AMD X3D CPU detected — game threads stay pinned to the 3D V-Cache CCD while background workers use the second CCD.");
            else if (hw.IsSymmetricMultiCcd)
                notes.Add($"Dual-CCD AMD Ryzen ({hw.L3DomainCount} CCDs) detected — you can also test '1st CCD Only' on the CPU Cores slider for lower cache latency.");
        }

        // 7. Helpful hardware notes
        if (hw.Vendor == GpuVendor.Amd && amdGen == AmdArch.Rdna2)
            notes.Add("RX 6000 (RDNA 2) detected — larp automatically selects native-speed FSR 3.1.6 (avoiding FSR 4 DP4a overhead) and unlocks all 8 CPU recording threads.");
        else if (hw.Vendor == GpuVendor.Amd && amdGen == AmdArch.Rdna3)
            notes.Add("RX 7000 (RDNA 3) detected — tuned upscaling for 2nd-gen RT; you can also try 'FSR 3.1 Quality/Balanced (Fast)' in Upscaler for extra FPS over WMMA FSR 4.");
        else if (hw.Vendor == GpuVendor.Amd && !hw.SupportsFsr4)
            notes.Add("Your AMD GPU automatically uses FSR 3.1 via the bundled FidelityFX runtime.");
        if (hw.Vendor == GpuVendor.Nvidia)
        {
            if (!hasDlssDll)
                notes.Add("Using bundled FSR 3.1 on NVIDIA (add bin\\dlss\\nvngx_dlss.dll if you prefer DLSS).");
            notes.Add("On NVIDIA GPUs, run 'larp.exe nv-profile --mb 2048' once from Admin PowerShell to prevent shader-heap crashes.");
        }
        if (hw.HasHybridGraphics)
            notes.Add("Multiple GPUs detected — ensure bin\\larp.exe is set to High Performance in Windows Graphics Settings.");
        if (hw.RamGiB > 0 && hw.RamGiB < 15.5)
            notes.Add("16 GB+ system RAM is strongly recommended — close browsers/background apps before playing.");

        // The profile's own values: its resolution (the monitor's recommendation for PS5 Pro, and wherever the
        // profile's size is larger than the display), its upscaler tier, frame generation 2x where it has it.
        var monitorResolution = resolution;
        if (profile.Resolution != "monitor")
        {
            var size = profile.Resolution.Split('x');
            var fits = hw.DisplayHeight <= 0
                || (size.Length == 2 && int.TryParse(size[1], out var profileHeight) && profileHeight <= hw.DisplayHeight);
            if (fits) resolution = profile.Resolution;
            // Below the display's own size it is shown in Exclusive Fullscreen, as the 1440p / 1080p cases above.
            if (resolution != monitorResolution) displayMode = "fullscreen";
        }
        upMode = profile.UpscalerMode;
        friendlyMode = upMode switch
        {
            "native" => "Native AA (100%)",
            "ultra quality" => "Ultra Quality (77%)",
            "quality" => "Quality (67%)",
            "balanced" => "Balanced (58%)",
            "performance" => "Performance (50%)",
            _ => upMode
        };
        notes.Insert(0, $"Profile {profile.Label} chosen for {hw.VramGiB:0.#} GB VRAM and {Math.Round(hw.RamGiB):0} GB RAM.");

        return new AutoConfigPreset
        {
            DisplayMode = displayMode,
            ConsoleProfile = consoleProfile,
            ProfileId = profile.Id,
            ProfileLabel = profile.Label,
            Family = familyPrefix,
            MonitorResolution = monitorResolution,
            Resolution = resolution,
            FrameRate = frameRate,
            UpscalerTag = $"{familyPrefix}:{upMode}",
            FrameGenTag = profile.FrameGen ? (useDlss ? "dlss2x" : "fsr2x") : "off",
            WaterPreset = waterPreset,
            StreamingPreset = streamingPreset,
            PipelineThreads = pipelineThreads,
            CorePlacementTag = corePlacementTag,
            AntiLagTag = "0",
            SkipIntro = true,
            UpscalerFriendly = $"{familyLabel} {friendlyMode}",
            Notes = notes
        };
    }

    public static string? CheckResolutionWarning(HardwareProfile hw, string configuredRes)
    {
        if (string.IsNullOrWhiteSpace(configuredRes) || hw.DisplayWidth <= 0 || hw.DisplayHeight <= 0)
            return null;
        var parts = configuredRes.Split('x', 'X');
        if (parts.Length == 2 && int.TryParse(parts[0], out var rw) && int.TryParse(parts[1], out var rh))
        {
            if (rw > hw.DisplayWidth || rh > hw.DisplayHeight)
                return $"Configured {rw}×{rh} exceeds your {hw.DisplayWidth}×{hw.DisplayHeight} monitor — click Auto to match your display.";
        }
        return null;
    }

    internal static AmdArch ClassifyAmdArch(GpuVendor vendor, string gpuName, uint deviceId = 0)
    {
        if (vendor != GpuVendor.Amd) return AmdArch.None;
        if (deviceId is >= 0x7500 and <= 0x75ff) return AmdArch.Rdna4;
        if (deviceId is >= 0x7440 and <= 0x749f) return AmdArch.Rdna3;
        if ((deviceId is >= 0x73a0 and <= 0x73ff) || (deviceId is >= 0x7420 and <= 0x743f)) return AmdArch.Rdna2;

        var n = PlainGpuName(gpuName);
        if (Regex.IsMatch(n, @"\b(RX\s*90\d\d|Radeon\s+AI\s+PRO\s+R9\d\d\d)\b", RegexOptions.IgnoreCase))
            return AmdArch.Rdna4;
        if (Regex.IsMatch(n, @"\b(RX\s*7\d\d\d|Radeon\s+(80[456]0S|8[89]0M|7[468]0M))\b", RegexOptions.IgnoreCase))
            return AmdArch.Rdna3;
        if (Regex.IsMatch(n, @"\bRX\s*6\d\d\d\b", RegexOptions.IgnoreCase))
            return AmdArch.Rdna2;
        return AmdArch.None;
    }

    /// <summary>
    /// Whether larp runs FSR 4 by default on this AMD GPU: RX 9000 / Radeon AI PRO (RDNA 4 native FP8)
    /// and RX 7000 / Strix (RDNA 3 / 3.5 WMMA). RX 6000 (RDNA 2) defaults to native-speed FSR 3.1.6 in larp
    /// to avoid the heavy 6–10 ms/frame DP4a FSR 4 fallback.
    /// </summary>
    internal static bool AmdRunsFsr4(GpuVendor vendor, string gpuName, AmdArch arch = AmdArch.None)
    {
        if (vendor != GpuVendor.Amd) return false;
        var resolved = arch != AmdArch.None ? arch : ClassifyAmdArch(vendor, gpuName);
        return resolved is AmdArch.Rdna4 or AmdArch.Rdna3;
    }

    /// <summary>
    /// Why this GPU cannot run larp, or null if it can. larp needs DirectX 12 Ultimate (hardware ray tracing,
    /// mesh shaders, Shader Model 6.6; docs/troubleshooting-and-crashes.md): NVIDIA RTX 20 or newer, AMD RX 6000
    /// or newer, Intel Arc. GTX cards, RX 5000 and older Radeons, and Intel UHD / Iris Xe graphics have none of it.
    /// </summary>
    /// <summary>The GPU name without "(R)" / "(TM)" marks, which Windows puts in ("Intel(R) Arc(TM) B580 Graphics").</summary>
    private static string PlainGpuName(string? gpuName) =>
        Regex.Replace(gpuName ?? "", @"\((R|TM)\)", " ", RegexOptions.IgnoreCase).Replace("  ", " ").Trim();

    /// <summary>
    /// Why larp's async compute queue cannot be used on this PC, or null if it can. The same rule as the engine's
    /// auto choice (<c>auto_on</c> in crates/larp-gpu/src/queues.rs): not RX 5000 or RX 6000 (the compute queue's
    /// waits cost more than the overlap saves there), and a CPU with 8+ fast cores plus lesser cores beside them,
    /// or 12+ fast cores (20+ logical processors where the topology is unknown).
    /// </summary>
    internal static string? AsyncComputeUnsupportedReason(HardwareProfile? hw, int fastCores, int lowerCores)
    {
        if (hw == null) return "this PC has not been scanned";
        if (UnsupportedGpuReason(hw.Vendor, hw.GpuName) != null)
            return $"{hw.GpuName} is not supported by larp";
        var rx5000 = hw.Vendor == GpuVendor.Amd
            && ((hw.DeviceId is >= 0x7310 and <= 0x737f)
                || Regex.IsMatch(PlainGpuName(hw.GpuName), @"\bRX\s*5\d\d\d\b", RegexOptions.IgnoreCase));
        if (hw.Vendor == GpuVendor.Amd && (hw.AmdGeneration == AmdArch.Rdna2 || rx5000))
            return $"{hw.GpuName} is RX 5000/6000 (RDNA 1/2): its compute queue waits cost more than the overlap saves";
        var cpuAllows = fastCores > 0 ? (fastCores >= 8 && lowerCores > 0) || fastCores >= 12 : hw.LogicalCores >= 20;
        if (!cpuAllows)
            return fastCores > 0
                ? $"{hw.CpuName} has {fastCores} fast + {lowerCores} lesser cores; it needs 8+ fast cores with lesser cores, or 12+ fast cores"
                : $"{hw.CpuName} has {hw.LogicalCores} logical processors; it needs 20+";
        return null;
    }

    internal static string? UnsupportedGpuReason(GpuVendor vendor, string gpuName)
    {
        var n = PlainGpuName(gpuName);
        bool unsupported = vendor switch
        {
            GpuVendor.Nvidia => Regex.IsMatch(n, @"\b(GTX|GT)\s*\d{3,4}\b", RegexOptions.IgnoreCase),
            GpuVendor.Amd => Regex.IsMatch(n, @"\bRX\s*(4\d\d|5\d\d|5\d\d\d)\b", RegexOptions.IgnoreCase)
                || Regex.IsMatch(n, @"\b(Vega|Radeon\s+VII|R[579]\s+\d{3})\b", RegexOptions.IgnoreCase),
            GpuVendor.Intel => Regex.IsMatch(n, @"\b(UHD|HD\s+Graphics|Iris)\b", RegexOptions.IgnoreCase)
                && !Regex.IsMatch(n, @"\bArc\b", RegexOptions.IgnoreCase),
            _ => false
        };
        return unsupported
            ? $"{n} is NOT supported: KittyGasm-More Orgasmic needs a DirectX 12 Ultimate GPU (hardware ray tracing, mesh shaders, " +
              "Shader Model 6.6) — NVIDIA RTX 20 series or newer, AMD Radeon RX 6000 or newer, or Intel Arc. " +
              "The game will most likely not start on this card; the safest settings below are only a fallback."
            : null;
    }

    internal static GpuTier ClassifyGpuTier(GpuVendor vendor, string gpuName, double vramGiB, AmdArch amdArch = AmdArch.None)
    {
        var n = PlainGpuName(gpuName);
        if (UnsupportedGpuReason(vendor, n) != null) return GpuTier.Low;
        if (vramGiB > 0 && vramGiB < 7.2) return GpuTier.Low;

        if (vendor == GpuVendor.Amd)
        {
            // Only RDNA 4 flagships (3rd-gen RT + native FP8) take Ultra; RDNA 3 flagships (7900 XTX / 7900 XT)
            // take High so their 2nd-gen RT cores get proper Quality/Balanced upscaling instead of 100% Native AA.
            if (Regex.IsMatch(n, @"\b(9070\s*XT|Radeon\s+AI\s+PRO\s+R97\d\d)\b", RegexOptions.IgnoreCase))
                return GpuTier.Ultra;
            if (Regex.IsMatch(n, @"\b(9070|7900\s*XTX|7900\s*XT)\b", RegexOptions.IgnoreCase))
                return GpuTier.High;
            if (Regex.IsMatch(n, @"\b(7900\s*GRE|7800\s*XT|6950\s*XT|6900\s*XT|6800\s*XT)\b", RegexOptions.IgnoreCase))
                return GpuTier.Mid;
            if (Regex.IsMatch(n, @"\b(9060\s*XT|7700\s*XT|6800|6750\s*XT|6700\s*XT)\b", RegexOptions.IgnoreCase))
                return vramGiB >= 11.5 ? GpuTier.Mid : GpuTier.Entry;
            // Note: RX 7600 XT has 16 GB VRAM on a 32-CU 128-bit Navi 33 die — keep Entry so it isn't pushed to 1440p HWRT.
            if (Regex.IsMatch(n, @"\b(9060|7600\s*XT|7600|6700|6650|6600)\b", RegexOptions.IgnoreCase))
                return GpuTier.Entry;
        }
        else if (vendor == GpuVendor.Nvidia)
        {
            if (Regex.IsMatch(n, @"\bRTX\s*(5090|5080|5070\s*Ti|4090|4080|4070\s*Ti\s*Super)\b", RegexOptions.IgnoreCase))
                return GpuTier.Ultra;
            if (Regex.IsMatch(n, @"\bRTX\s*(5070|4070\s*Ti|4070\s*Super|3090|3080\s*Ti)\b", RegexOptions.IgnoreCase))
                return GpuTier.High;
            if (Regex.IsMatch(n, @"\bRTX\s*(4070|3080|3070|5060\s*Ti|4060\s*Ti)\b", RegexOptions.IgnoreCase))
                return vramGiB >= 11.5 ? GpuTier.Mid : GpuTier.Entry;
            if (Regex.IsMatch(n, @"\bRTX\s*(5060|4060|3060|2080|2070|2060)\b", RegexOptions.IgnoreCase))
                return GpuTier.Entry;
            if (Regex.IsMatch(n, @"\bRTX\s*(3050|2050)\b", RegexOptions.IgnoreCase))
                return GpuTier.Low;
        }
        else if (vendor == GpuVendor.Intel)
        {
            if (Regex.IsMatch(n, @"\bArc\s*(B580|A770)\b", RegexOptions.IgnoreCase) && vramGiB >= 11.5)
                return GpuTier.Mid;
            if (Regex.IsMatch(n, @"\bArc\s*(B570|A750|A580)\b", RegexOptions.IgnoreCase))
                return GpuTier.Entry;
            return GpuTier.Low;
        }

        // Generic VRAM fallback for newer/unlisted GPUs
        if (vramGiB >= 15.0) return GpuTier.High;
        if (vramGiB >= 11.0) return GpuTier.Mid;
        if (vramGiB >= 7.5) return GpuTier.Entry;
        return GpuTier.Low;
    }

    // ─────────────────────────── Native Detection ───────────────────────────

    private static string ReadCpuName()
    {
        try
        {
            var val = Registry.GetValue(
                @"HKEY_LOCAL_MACHINE\HARDWARE\DESCRIPTION\System\CentralProcessor\0",
                "ProcessorNameString",
                null) as string;
            if (!string.IsNullOrWhiteSpace(val))
                return Regex.Replace(val, @"\s+", " ").Trim();
        }
        catch { }
        return "Unknown CPU";
    }

    private static (int PhysicalCores, int LogicalCores, int PCores, int ECores, int L3Domains, bool AsymmetricL3) DetectCpuTopology()
    {
        var fallbackLogical = Environment.ProcessorCount;
        var (l3Domains, asymL3) = DetectL3Topology();
        try
        {
            int len = 0;
            GetLogicalProcessorInformationEx(0 /* RelationProcessorCore */, IntPtr.Zero, ref len);
            if (len <= 0) return (0, fallbackLogical, 0, 0, l3Domains, asymL3);

            var buf = Marshal.AllocHGlobal(len);
            try
            {
                if (!GetLogicalProcessorInformationEx(0, buf, ref len))
                    return (0, fallbackLogical, 0, 0, l3Domains, asymL3);

                var cores = new List<(byte EffClass, int Threads)>();
                int offset = 0;
                while (offset + 32 <= len)
                {
                    int relationship = Marshal.ReadInt32(buf, offset);
                    int size = Marshal.ReadInt32(buf, offset + 4);
                    if (size <= 0 || offset + size > len) break;

                    if (relationship == 0) // RelationProcessorCore
                    {
                        byte effClass = Marshal.ReadByte(buf, offset + 9);
                        ushort groupCount = (ushort)Marshal.ReadInt16(buf, offset + 30);
                        int threads = 0;
                        int gOff = offset + 32;
                        for (int g = 0; g < groupCount && gOff + 16 <= offset + size; g++)
                        {
                            ulong mask = (ulong)Marshal.ReadInt64(buf, gOff);
                            threads += BitOperations.PopCount(mask);
                            gOff += 16;
                        }
                        cores.Add((effClass, Math.Max(1, threads)));
                    }
                    offset += size;
                }

                if (cores.Count == 0)
                    return (0, fallbackLogical, 0, 0, l3Domains, asymL3);

                int phys = cores.Count;
                int log = cores.Sum(c => c.Threads);
                var distinctClasses = cores.Select(c => c.EffClass).Distinct().Count();
                if (distinctClasses > 1)
                {
                    byte maxEff = cores.Max(c => c.EffClass);
                    int pCores = cores.Count(c => c.EffClass == maxEff);
                    int eCores = phys - pCores;
                    return (phys, log, pCores, eCores, l3Domains, asymL3);
                }
                return (phys, log, 0, 0, l3Domains, asymL3);
            }
            finally
            {
                Marshal.FreeHGlobal(buf);
            }
        }
        catch
        {
            return (0, fallbackLogical, 0, 0, l3Domains, asymL3);
        }
    }

    private static (int Domains, bool Asymmetric) DetectL3Topology()
    {
        try
        {
            int len = 0;
            GetLogicalProcessorInformationEx(2 /* RelationCache */, IntPtr.Zero, ref len);
            if (len <= 0) return (1, false);
            var buf = Marshal.AllocHGlobal(len);
            try
            {
                if (!GetLogicalProcessorInformationEx(2, buf, ref len))
                    return (1, false);
                var l3Sizes = new List<uint>();
                int offset = 0;
                while (offset + 56 <= len)
                {
                    int relationship = Marshal.ReadInt32(buf, offset);
                    int size = Marshal.ReadInt32(buf, offset + 4);
                    if (size <= 0 || offset + size > len) break;
                    if (relationship == 2) // RelationCache
                    {
                        byte level = Marshal.ReadByte(buf, offset + 8);
                        uint cacheSize = (uint)Marshal.ReadInt32(buf, offset + 12);
                        if (level == 3 && cacheSize > 0)
                            l3Sizes.Add(cacheSize);
                    }
                    offset += size;
                }
                if (l3Sizes.Count <= 1) return (Math.Max(1, l3Sizes.Count), false);
                bool asym = l3Sizes.Distinct().Count() > 1;
                return (l3Sizes.Count, asym);
            }
            finally
            {
                Marshal.FreeHGlobal(buf);
            }
        }
        catch
        {
            return (1, false);
        }
    }

    private static double DetectRamGiB()
    {
        try
        {
            var status = new MEMORYSTATUSEX { dwLength = (uint)Marshal.SizeOf<MEMORYSTATUSEX>() };
            if (GlobalMemoryStatusEx(ref status))
                return status.ullTotalPhys / (1024.0 * 1024.0 * 1024.0);
        }
        catch { }
        return 0;
    }

    private static (int Width, int Height, int RefreshHz, int ScalePercent) DetectPrimaryDisplay()
    {
        int scalePct = 100;
        try
        {
            uint dpi = GetDpiForSystem();
            if (dpi >= 96) scalePct = (int)Math.Round(dpi * 100.0 / 96.0);
        }
        catch { }

        try
        {
            var dm = new DEVMODEW { dmSize = (ushort)Marshal.SizeOf<DEVMODEW>() };
            if (EnumDisplaySettingsW(null, -1 /* ENUM_CURRENT_SETTINGS */, ref dm) && dm.dmPelsWidth > 0 && dm.dmPelsHeight > 0)
            {
                return (dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency > 0 ? dm.dmDisplayFrequency : 60, scalePct);
            }
        }
        catch { }
        return (1920, 1080, 60, scalePct);
    }

    private static (string Name, GpuVendor Vendor, uint DeviceId, double VramGiB, bool HasHybrid) DetectBestGpu()
    {
        IntPtr factory = IntPtr.Zero;
        try
        {
            var iidFactory1 = new Guid("770aae78-f26f-4dba-a829-253c83d1b387");
            int hr = CreateDXGIFactory1(in iidFactory1, out factory);
            if (hr < 0 || factory == IntPtr.Zero)
                return ("Unknown GPU", GpuVendor.Unknown, 0, 0, false);

            var factoryVtbl = Marshal.ReadIntPtr(factory);
            var enumAdapters1Ptr = Marshal.ReadIntPtr(factoryVtbl, 12 * IntPtr.Size);
            var enumAdapters1 = Marshal.GetDelegateForFunctionPointer<EnumAdapters1Delegate>(enumAdapters1Ptr);

            var hwAdapters = new List<(string Name, GpuVendor Vendor, uint DeviceId, ulong VramBytes)>();
            for (uint i = 0; i < 16; i++)
            {
                int ehr = enumAdapters1(factory, i, out var adapter);
                if (ehr < 0 || adapter == IntPtr.Zero) break;

                try
                {
                    var adapterVtbl = Marshal.ReadIntPtr(adapter);
                    var getDesc1Ptr = Marshal.ReadIntPtr(adapterVtbl, 10 * IntPtr.Size);
                    var getDesc1 = Marshal.GetDelegateForFunctionPointer<GetDesc1Delegate>(getDesc1Ptr);

                    if (getDesc1(adapter, out var desc) >= 0)
                    {
                        const uint DXGI_ADAPTER_FLAG_SOFTWARE = 2;
                        if ((desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) != 0)
                            continue;

                        var vendor = desc.VendorId switch
                        {
                            0x1002 => GpuVendor.Amd,
                            0x10DE => GpuVendor.Nvidia,
                            0x8086 => GpuVendor.Intel,
                            _ => GpuVendor.Unknown
                        };
                        var name = (desc.Description ?? "").Trim();
                        if (string.IsNullOrEmpty(name)) continue;
                        hwAdapters.Add((name, vendor, desc.DeviceId, desc.DedicatedVideoMemory.ToUInt64()));
                    }
                }
                finally
                {
                    Marshal.Release(adapter);
                }
            }

            if (hwAdapters.Count == 0)
                return ("Unknown GPU", GpuVendor.Unknown, 0, 0, false);

            // Pick adapter with highest dedicated VRAM (discrete GPU always wins over iGPU)
            var best = hwAdapters
                .OrderByDescending(a => a.VramBytes)
                .ThenByDescending(a => a.Vendor is GpuVendor.Amd or GpuVendor.Nvidia ? 1 : 0)
                .First();

            bool hasHybrid = hwAdapters.Count > 1
                && hwAdapters.Any(a => a.VramBytes < 2UL * 1024 * 1024 * 1024);

            return (best.Name, best.Vendor, best.DeviceId, best.VramBytes / (1024.0 * 1024.0 * 1024.0), hasHybrid);
        }
        catch
        {
            return ("Unknown GPU", GpuVendor.Unknown, 0, 0, false);
        }
        finally
        {
            if (factory != IntPtr.Zero)
                Marshal.Release(factory);
        }
    }

    // ─────────────────────────── Win32 / DXGI P/Invoke ───────────────────────────

    [DllImport("dxgi.dll")]
    private static extern int CreateDXGIFactory1(in Guid riid, out IntPtr ppFactory);

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    private delegate int EnumAdapters1Delegate(IntPtr factory, uint adapter, out IntPtr ppAdapter);

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    private delegate int GetDesc1Delegate(IntPtr adapter, out DXGI_ADAPTER_DESC1 pDesc);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct DXGI_ADAPTER_DESC1
    {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)]
        public string Description;
        public uint VendorId;
        public uint DeviceId;
        public uint SubSysId;
        public uint Revision;
        public UIntPtr DedicatedVideoMemory;
        public UIntPtr DedicatedSystemMemory;
        public UIntPtr SharedSystemMemory;
        public long AdapterLuid;
        public uint Flags;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetLogicalProcessorInformationEx(int relationshipType, IntPtr buffer, ref int returnedLength);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GlobalMemoryStatusEx(ref MEMORYSTATUSEX lpBuffer);

    [StructLayout(LayoutKind.Sequential)]
    private struct MEMORYSTATUSEX
    {
        public uint dwLength;
        public uint dwMemoryLoad;
        public ulong ullTotalPhys;
        public ulong ullAvailPhys;
        public ulong ullTotalPageFile;
        public ulong ullAvailPageFile;
        public ulong ullTotalVirtual;
        public ulong ullAvailVirtual;
        public ulong ullAvailExtendedVirtual;
    }

    [DllImport("user32.dll")]
    private static extern uint GetDpiForSystem();

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool EnumDisplaySettingsW(string? lpszDeviceName, int iModeNum, ref DEVMODEW lpDevMode);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct DEVMODEW
    {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)]
        public string dmDeviceName;
        public ushort dmSpecVersion;
        public ushort dmDriverVersion;
        public ushort dmSize;
        public ushort dmDriverExtra;
        public uint dmFields;
        public int dmPositionX;
        public int dmPositionY;
        public uint dmDisplayOrientation;
        public uint dmDisplayFixedOutput;
        public short dmColor;
        public short dmDuplex;
        public short dmYResolution;
        public short dmTTOption;
        public short dmCollate;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)]
        public string dmFormName;
        public ushort dmLogPixels;
        public uint dmBitsPerPel;
        public int dmPelsWidth;
        public int dmPelsHeight;
        public uint dmDisplayFlags;
        public int dmDisplayFrequency;
        public uint dmICMMethod;
        public uint dmICMIntent;
        public uint dmMediaType;
        public uint dmDitherType;
        public uint dmReserved1;
        public uint dmReserved2;
        public uint dmPanningWidth;
        public uint dmPanningHeight;
    }
}
