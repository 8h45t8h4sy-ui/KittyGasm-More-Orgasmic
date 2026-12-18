using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Text;
using System.Text.RegularExpressions;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Animation;
using System.Windows.Media.Imaging;

namespace CnfLauncher;

public partial class MainWindow : Window
{
    internal static readonly string CnfRoot = ResolveCnfRoot();

    private static string ResolveCnfRoot()
    {
        var beside = AppContext.BaseDirectory.TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar);
        if (File.Exists(Path.Combine(beside, "bin", "launch.ps1")))
            return beside;
        return Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
            "CNF-Larp");
    }
    private static readonly string LaunchPs1 = Path.Combine(CnfRoot, "bin", "launch.ps1");
    private static readonly string BuildTxt = Path.Combine(CnfRoot, "BUILD.txt");
    private static readonly string PlayLog = Path.Combine(CnfRoot, "logs", "play.log");
    private static readonly string TitleDataDir = Path.Combine(CnfRoot, "data", "7952987A");
    private static readonly string SettingsIni = Path.Combine(TitleDataDir, "settings.ini");
    private static readonly string MenuIni = Path.Combine(TitleDataDir, "menu_style.ini");
    private static readonly string OptionsIni = Path.Combine(CnfRoot, "options.ini");

    private bool _loading;
    private bool _running;
    private bool _updating;
    private bool _nrEnabled;
    private string _nrScale = "1";
    private bool _wrongGpuSr;
    private string _rrMode = "off";
    private int? _lastCrashExitCode;
    private ReleaseInfo? _availableUpdate;
    private HardwareProfile? _hardware;
    private Storyboard? _clockTick;

    private string _customSavesDir = "";

    public MainWindow()
    {
        InitializeComponent();
        WireAutoSave();
        Closing += (_, _) => TryAutoSave();
        Loaded += (_, _) =>
        {
            _hardware = HardwareAdvisor.Detect();
            ApplyHardwareLabels(_hardware);
            var hadSettingsBefore = File.Exists(SettingsIni);
            LoadFromDisk();
            // An update that could not finish leaves logs\update-failed.txt (tag|reason): say so once.
            ShowFailedUpdate();
            _clockTick = FindResource("KitCatClockTick") as Storyboard;
            _clockTick?.Begin(this, isControllable: true);

            var args = Environment.GetCommandLineArgs();
            var verifyUi = false;
            for (int i = 1; i < args.Length - 1; i++)
            {
                if (args[i] == "--verify-ui")
                {
                    verifyUi = true;
                    VerifyAndScreenshot(args[i + 1]);
                    Close();
                    break;
                }
                if (args[i] == "--verify-versions")
                {
                    verifyUi = true;
                    var outPng = args[i + 1];
                    _ = Dispatcher.InvokeAsync(async () =>
                    {
                        var vw = new VersionsWindow(CnfRoot, BuildTxt) { Owner = this };
                        vw.Show();
                        await Task.Delay(2500);
                        vw.UpdateLayout();
                        var rtb = new RenderTargetBitmap(
                            (int)Math.Ceiling(vw.ActualWidth),
                            (int)Math.Ceiling(vw.ActualHeight),
                            96, 96, PixelFormats.Pbgra32);
                        rtb.Render(vw);
                        var enc = new PngBitmapEncoder();
                        enc.Frames.Add(BitmapFrame.Create(rtb));
                        using (var fs = File.Create(outPng)) enc.Save(fs);
                        vw.Close();
                        Close();
                    }, System.Windows.Threading.DispatcherPriority.ApplicationIdle);
                    break;
                }
                if (args[i] == "--test-update")
                {
                    verifyUi = true;
                    var outPath = args[i + 1];
                    _ = Task.Run(async () =>
                    {
                        var r = await Updater.CheckLatestReleaseAsync(BuildTxt);
                        var line = $"current={Updater.FormatVersion(r.CurrentVersion)} latest={r.Latest?.TagName ?? "none"} available={r.UpdateAvailable} error={r.Error ?? "none"} url={r.Latest?.HtmlUrl ?? "none"}";
                        File.WriteAllText(outPath, line + Environment.NewLine);
                        Dispatcher.Invoke(Close);
                    });
                    break;
                }
                if (args[i] == "--test-save")
                {
                    // Writes launch.ps1 / settings the way Play does (without starting anything); reports to <file>.
                    verifyUi = true;
                    string result;
                    try { SaveToDisk(); result = "saved; cold=" + IsPipelineCacheCold(out var n) + " cached=" + n; }
                    catch (Exception ex) { result = "failed: " + ex.Message; }
                    File.WriteAllText(args[i + 1], result + Environment.NewLine);
                    Close();
                    break;
                }
                if (args[i] == "--test-ps-error")
                {
                    // Parses a captured PowerShell stderr file the way Play does; writes the message to <file>.parsed.txt
                    verifyUi = true;
                    var input = args[i + 1];
                    File.WriteAllText(input + ".parsed.txt", (FirstPowerShellError(File.ReadAllText(input)) ?? "(none)") + Environment.NewLine);
                    Close();
                    break;
                }
                if (args[i] == "--test-fsr")
                {
                    // Checks bin\fsr, downloads what is missing the way the button does, checks again; reports to <file>.
                    verifyUi = true;
                    var outPath = args[i + 1];
                    _ = Task.Run(async () =>
                    {
                        var sb = new StringBuilder();
                        sb.AppendLine("root=" + CnfRoot);
                        sb.AppendLine("missing_before=" + string.Join(",", FsrLibraries.Missing(CnfRoot)));
                        try
                        {
                            var last = -1;
                            await FsrLibraries.DownloadMissingAsync(CnfRoot, new Progress<int>(p => last = p));
                            sb.AppendLine("download=ok");
                        }
                        catch (Exception ex) { sb.AppendLine("download=failed: " + ex.Message); }
                        sb.AppendLine("missing_after=" + string.Join(",", FsrLibraries.Missing(CnfRoot)));
                        File.WriteAllText(outPath, sb.ToString());
                        Dispatcher.Invoke(Close);
                    });
                    break;
                }
                if (args[i] == "--test-shader-cache")
                {
                    // Builds a throwaway cache in a temp folder, measures it, clears it the way the Cache button does
                    // (with a leftover aside folder of an earlier cut-short clear), and reports to <file>. The install's
                    // own cache is not touched.
                    verifyUi = true;
                    var outPath = args[i + 1];
                    var sb = new StringBuilder();
                    var temp = Path.Combine(Path.GetTempPath(), "cnf-shader-cache-test-" + Guid.NewGuid().ToString("N"));
                    try
                    {
                        var dir = Path.Combine(temp, "cache", "shaders");
                        for (var d = 0; d < 3; d++)
                        {
                            var sub = Directory.CreateDirectory(Path.Combine(dir, $"{d:x2}"));
                            for (var f = 0; f < 4; f++) File.WriteAllBytes(Path.Combine(sub.FullName, new string((char)('a' + f), 62)), new byte[100]);
                        }
                        var leftover = Directory.CreateDirectory(Path.Combine(temp, "cache", "shaders-clearing-20000101000000", "00"));
                        File.WriteAllBytes(Path.Combine(leftover.FullName, "x"), new byte[50]);
                        File.SetAttributes(Path.Combine(dir, "00", new string('a', 62)), FileAttributes.ReadOnly);
                        var (files, bytes) = ShaderCache.Measure(dir);
                        sb.AppendLine($"measured={files} files {bytes} bytes");
                        var (removed, freed) = ShaderCache.Clear(dir);
                        sb.AppendLine($"cleared={removed} files {freed} bytes");
                        var left = Directory.EnumerateFileSystemEntries(Path.Combine(temp, "cache")).Select(Path.GetFileName);
                        sb.AppendLine("left_in_cache=" + string.Join(",", left));
                        sb.AppendLine((files == 12 && bytes == 1200 && removed == 13 && freed == 1250 && !left.Any()) ? "result=ok" : "result=FAILED");
                    }
                    catch (Exception ex) { sb.AppendLine("result=FAILED " + ex.Message); }
                    finally { try { Directory.Delete(temp, recursive: true); } catch { } }
                    File.WriteAllText(outPath, sb.ToString());
                    Close();
                    break;
                }
                if (args[i] == "--test-hw")
                {
                    verifyUi = true;
                    RunHardwareSelfTest(args[i + 1]);
                    Close();
                    break;
                }
            }
            if (!verifyUi)
            {
                if (!hadSettingsBefore && _hardware != null)
                {
                    Dispatcher.BeginInvoke(() => PromptAutoConfigure(isFirstRun: true));
                }
                _ = CheckForUpdatesAsync(silent: true);
            }
        };
    }

    private void VerifyAndScreenshot(string pngPath)
    {
        UpdateLayout();
        var rtb = new RenderTargetBitmap((int)Width, (int)Height, 96, 96, PixelFormats.Pbgra32);
        rtb.Render(RootCanvas);
        Directory.CreateDirectory(Path.GetDirectoryName(pngPath)!);
        using (var fs = File.Create(pngPath))
        {
            var enc = new PngBitmapEncoder();
            enc.Frames.Add(BitmapFrame.Create(rtb));
            enc.Save(fs);
        }

        // Verify hit-testing for Minimize, Close, Play, and Belly clipping
        static string CheckHit(Visual root, FrameworkElement el)
        {
            var pt = el.TransformToAncestor(root).Transform(new Point(el.ActualWidth / 2, el.ActualHeight / 2));
            var hit = VisualTreeHelper.HitTest(root, pt)?.VisualHit;
            DependencyObject? cur = hit;
            while (cur != null)
            {
                if (ReferenceEquals(cur, el)) return $"OK ({pt.X:0},{pt.Y:0})";
                cur = VisualTreeHelper.GetParent(cur);
            }
            return $"BLOCKED at ({pt.X:0},{pt.Y:0}) by {hit?.GetType().Name ?? "null"}";
        }

        var report = new StringBuilder();
        report.AppendLine("MinimizeButton: " + CheckHit(RootCanvas, MinimizeButton));
        report.AppendLine("CloseButton:    " + CheckHit(RootCanvas, CloseButton));
        report.AppendLine("AutoConfigBtn:  " + CheckHit(RootCanvas, AutoConfigButton));
        report.AppendLine("PlayButton:     " + CheckHit(RootCanvas, PlayButton));
        report.AppendLine("UpdateButton:   " + CheckHit(RootCanvas, UpdateButton));
        report.AppendLine("VersionsButton: " + CheckHit(RootCanvas, VersionsButton));
        report.AppendLine("BugButton:      " + CheckHit(RootCanvas, BugButton));
        report.AppendLine("ClearCacheBtn:  " + CheckHit(RootCanvas, ClearCacheButton));
        report.AppendLine("SavesFolderBtn: " + CheckHit(RootCanvas, SavesFolderButton));
        report.AppendLine("OpenSettingsBtn:" + CheckHit(RootCanvas, OpenSettingsButton));
        report.AppendLine("QuitButton:     " + CheckHit(RootCanvas, QuitButton));
        report.AppendLine("DisplayModeBox: " + CheckHit(RootCanvas, DisplayModeBox));
        report.AppendLine("ResolutionBox:  " + CheckHit(RootCanvas, ResolutionBox));
        report.AppendLine("FrameRateBox:   " + CheckHit(RootCanvas, FrameRateBox));
        report.AppendLine("UpscalerBox:    " + CheckHit(RootCanvas, UpscalerBox));
        report.AppendLine("FrameGenBox:    " + CheckHit(RootCanvas, FrameGenBox));
        report.AppendLine("ControlsBox:    " + CheckHit(RootCanvas, ControlsBox));
        report.AppendLine("ConsoleBox:     " + CheckHit(RootCanvas, ConsoleBox));
        report.AppendLine("DlssButton:     " + CheckHit(RootCanvas, DlssButton));
        report.AppendLine("StreamingBox:   " + CheckHit(RootCanvas, StreamingBox));
        report.AppendLine("PipelineSlider: " + CheckHit(RootCanvas, PipelineThreadsSlider));
        report.AppendLine("CorePlacement:  " + CheckHit(RootCanvas, CorePlacementSlider));
        report.AppendLine("AntiLagBox:     " + CheckHit(RootCanvas, AntiLagBox));
        report.AppendLine("HdrCheck:       " + CheckHit(RootCanvas, HdrCheck));
        report.AppendLine("GameStatusPill: " + CheckHit(RootCanvas, GameStatusPill));
        report.AppendLine("CacheCold:      " + IsPipelineCacheCold(out var cachedNow) + " (" + cachedNow + " pipelines cached)");
        report.AppendLine("GameStatus:     " + GameStatusText.Text + " | missing: " + string.Join(", ", GameSetup.MissingInstallFiles()) + " | root: " + CnfRoot);
        var playBottom = PlayButton.TransformToAncestor(RootCanvas).Transform(new Point(0, PlayButton.ActualHeight)).Y;
        report.AppendLine($"PlayButton bottom Y={playBottom:0.0} (torso bottom=820, belly inner bottom~784)");
        File.WriteAllText(Path.ChangeExtension(pngPath, ".txt"), report.ToString());
    }

    private void DragZone_MouseLeftButtonDown(object sender, MouseButtonEventArgs e)
    {
        if (e.ButtonState == MouseButtonState.Pressed)
        {
            try { DragMove(); } catch { }
        }
    }

    private void WireAutoSave()
    {
        ComboBox[] combos =
        {
            DisplayModeBox, ResolutionBox, FrameRateBox, UpscalerBox, FrameGenBox,
            ControlsBox, StreamingBox, AntiLagBox,
        };
        foreach (var cb in combos)
            cb.SelectionChanged += (_, _) => TryAutoSave();

        CheckBox[] checks = { SkipIntroCheck, HdrCheck };
        foreach (var chk in checks)
        {
            chk.Checked += (_, _) => TryAutoSave();
            chk.Unchecked += (_, _) => TryAutoSave();
        }
    }

    private void TryAutoSave()
    {
        if (_loading || _running || _updating) return;
        try
        {
            SaveToDisk();
            if (StatusText != null)
            {
                StatusText.Foreground = (Brush)FindResource("AccentGreen");
                StatusText.Text = "✓ Settings saved automatically.";
            }
        }
        catch (Exception ex)
        {
            if (StatusText != null)
            {
                StatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FB7185"));
                StatusText.Text = "✕ Could not auto-save settings: " + ex.Message;
            }
        }
    }

    private void Minimize_Click(object sender, RoutedEventArgs e) => WindowState = WindowState.Minimized;

    private void LoadFromDisk()
    {
        _loading = true;
        try
        {
            // Build info + compact detected hardware tag
            string buildLabel;
            if (File.Exists(BuildTxt))
            {
                var firstLine = File.ReadLines(BuildTxt)
                    .Select(l => l.Trim())
                    .FirstOrDefault(l => !string.IsNullOrEmpty(l)) ?? "KittyGasm-More Orgasmic";
                var idx = firstLine.IndexOf(" - bin\\", StringComparison.OrdinalIgnoreCase);
                buildLabel = idx > 0 ? firstLine[..idx] : firstLine;
                if (buildLabel.Length > 42) buildLabel = buildLabel[..42];
            }
            else
            {
                buildLabel = "KittyGasm-More Orgasmic";
            }
            if (_hardware != null && _hardware.VramGiB >= 1.0)
            {
                BuildInfoText.Text = $"{buildLabel}  •  {_hardware.ShortGpuLabel()}  •  {_hardware.DisplayWidth}×{_hardware.DisplayHeight}";
            }
            else
            {
                BuildInfoText.Text = buildLabel;
            }

            // Game folder / executable check (set in the setup popup)
            RefreshGameStatus();

            // Read launch.ps1 env vars
            var launchText = File.Exists(LaunchPs1) ? File.ReadAllText(LaunchPs1) : "";
            var displayMode = ReadPsEnv(launchText, "LARP_DISPLAY_MODE") ?? "borderless";
            var controls = ReadPsEnv(launchText, "LARP_CONTROLS") ?? "auto";
            var skipIntro = (ReadPsEnv(launchText, "LARP_SKIP_INTRO") ?? "1") == "1";
            var dsWorkersRaw = ReadPsEnv(launchText, "LARP_DSTORAGE_WORKERS");
            var preloadEnv = ReadPsEnv(launchText, "LARP_PRELOAD_THREADS");
            var preloadThreads = preloadEnv != null
                ? preloadEnv.Trim()
                : (_hardware is { RamGiB: > 0 and < 15.5 } ? (_hardware.PhysicalCores <= 6 ? "4" : "6") : "");
            var antiLag = ReadPsEnv(launchText, "LARP_ANTILAG2") ?? "0";
            var hdrEnv = (ReadPsEnv(launchText, "LARP_HDR") ?? "").Trim();
            var fsrVerEnv = (ReadPsEnv(launchText, "LARP_FSR_VERSION") ?? "").Trim();
            _customSavesDir = (ReadPsEnv(launchText, "LARP_SAVES_DIR") ?? "").Trim();
            RefreshSavesControls();

            SelectTag(DisplayModeBox, displayMode, "borderless");
            SelectTag(ControlsBox, controls, "auto");
            SkipIntroCheck.IsChecked = skipIntro;
            LoadCorePlacement();
            LoadProfileState();
            LoadPipelineThreads(preloadThreads);
            SelectTag(StreamingBox, InferStreamingTag(dsWorkersRaw), "auto");
            SelectTag(AntiLagBox, antiLag == "1" ? "1" : "0", "0");

            // Read settings.ini (safe console-stock fallbacks when keys are unset)
            var s = ParseIni(SettingsIni);
            SelectTag(ResolutionBox, Get(s, "resolution", "2560x1440"), "2560x1440");
            SelectTag(FrameRateBox, Get(s, "frame_rate", "60"), "60");

            var upscaler = Get(s, "upscaler", "fsr").ToLowerInvariant();
            var upMode = Get(s, "upscaler_mode", "quality").ToLowerInvariant();
            var scaleMode = Get(s, "scaling_mode", "2/3").ToLowerInvariant();
            var activePrefix = (_hardware?.Vendor == GpuVendor.Nvidia && HardwareAdvisor.HasDlssDll(CnfRoot)) ? "dlss" : "fsr";
            var useFastFsr3Tag = upscaler == "fsr"
                && _hardware is { Vendor: GpuVendor.Amd, SupportsFsr4: true }
                && fsrVerEnv.StartsWith("3", StringComparison.OrdinalIgnoreCase)
                && upMode is "quality" or "balanced" or "performance";
            var useOptInFsr4Tag = upscaler == "fsr"
                && _hardware is { Vendor: GpuVendor.Amd, SupportsFsr4: false, AmdGeneration: AmdArch.Rdna2 }
                && fsrVerEnv.StartsWith("4", StringComparison.OrdinalIgnoreCase)
                && upMode is "native" or "quality" or "balanced" or "performance";
            var upscalerTag = useFastFsr3Tag
                ? "fsr3:" + upMode
                : useOptInFsr4Tag
                    ? "fsr4:" + upMode
                    : (upscaler == "fsr" || upscaler == "dlss")
                        ? activePrefix + ":" + upMode
                        : (scaleMode == "1/1" ? "off:1/1" : "off:2/3");
            SelectTag(UpscalerBox, upscalerTag, activePrefix + ":quality");

            var fg = Get(s, "frame_generation", "off").ToLowerInvariant();
            var fgGen = Get(s, "frame_generator", "default").ToLowerInvariant();
            SelectTag(FrameGenBox,
                fgGen == "dlss" && fg is "2x" or "3x" or "4x" ? "dlss" + fg : fg == "2x" ? "fsr2x" : "off", "off");
            var menu = ParseIni(MenuIni);
            // Intel XeSS frame generation can be set either in launch.ps1 (LARP_XESS_FG) or F10 menu_style.ini (xess_fg).
            var xessFg = ReadPsEnv(launchText, "LARP_XESS_FG") ?? "0";
            if (xessFg is not ("2" or "3" or "4"))
            {
                var xessMenu = Get(menu, "xess_fg", Get(s, "xess_fg", "0")).Trim();
                if (xessMenu is "2" or "3" or "4") xessFg = xessMenu;
            }
            if (xessFg is "2" or "3" or "4") SelectTag(FrameGenBox, "xess" + xessFg + "x", "off");
            UpdateFrameGenEnabled();
            // DLSS 5 Neural Rendering & Ray Reconstruction state (edited via the ✦ DLSS pill popup)
            _nrEnabled = (ReadPsEnv(launchText, "LARP_NR") ?? "").Length > 0;
            _nrScale = NrScaleTag(ReadNrWorkingScale());

            var hdrIni = Get(s, "hdr", "off").Trim();
            var hdrOn = hdrEnv.Length > 0
                ? (hdrEnv == "1" || hdrEnv.Equals("on", StringComparison.OrdinalIgnoreCase) || hdrEnv.Equals("true", StringComparison.OrdinalIgnoreCase))
                : (hdrIni == "1" || hdrIni.Equals("on", StringComparison.OrdinalIgnoreCase) || hdrIni.Equals("true", StringComparison.OrdinalIgnoreCase));
            HdrCheck.IsChecked = hdrOn;

            var rrTag = Get(s, "ray_reconstruction", "off").Trim().ToLowerInvariant();
            if (rrTag != "auto" && rrTag != "fsr" && rrTag != "wronggpu") rrTag = "off";
            _rrMode = rrTag;
            var wgSrIni = Get(s, "wronggpu_sr", "off").Trim();
            _wrongGpuSr = wgSrIni == "1" || wgSrIni.Equals("on", StringComparison.OrdinalIgnoreCase) || wgSrIni.Equals("true", StringComparison.OrdinalIgnoreCase);
            RefreshDlssPill();


            // Console & menu.ini (F10 overlay opacity `see` is owned by the in-game F10 menu)
            SelectConsoleBox(Get(menu, "console", "series-x"));

            var resWarn = _hardware != null
                ? HardwareAdvisor.CheckResolutionWarning(_hardware, SelectedTag(ResolutionBox))
                : null;
            if (!string.IsNullOrEmpty(resWarn))
            {
                StatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
                StatusText.Text = resWarn;
            }
            else
            {
                StatusText.Foreground = (Brush)FindResource("TextMuted");
                StatusText.Text = "Settings loaded from " + SettingsIni;
            }
        }
        finally
        {
            _loading = false;
        }
    }

    private bool RefreshGameStatus()
    {
        var missing = GameSetup.MissingInstallFiles();
        if (missing.Count > 0)
        {
            // The install itself is incomplete: say so first, the game paths do not matter yet.
            GameStatusText.Text = "✕ Install Incomplete";
            GameStatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FB7185"));
            GameStatusPill.Background = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#2A1320"));
            GameStatusPill.BorderBrush = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#7F1D3A"));
            GameStatusPill.ToolTip = $"Missing from {CnfRoot}:\n  " + string.Join("\n  ", missing) + "\n\nClick for how to fix it.";
            PlayButton.IsEnabled = !_running && !_updating; // Play explains the problem instead of doing nothing
            return false;
        }

        var paths = GameSetup.Load();
        var ok = GameSetup.IsReady(paths);
        GameStatusText.Text = ok ? "✓ Game Ready" : "✕ Game Not Found";
        GameStatusText.Foreground = ok
            ? (Brush)FindResource("AccentGreen")
            : new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FB7185"));
        GameStatusPill.Background = new SolidColorBrush((Color)ColorConverter.ConvertFromString(ok ? "#132A1F" : "#2A1320"));
        GameStatusPill.BorderBrush = new SolidColorBrush((Color)ColorConverter.ConvertFromString(ok ? "#1F5137" : "#7F1D3A"));
        GameStatusPill.ToolTip = (ok
            ? $"Game folder: {paths.GameDir}\nExecutable: {paths.GameExe}"
            : "The game folder or executable is missing.")
            + "\n\nClick to change the game folder / executable.";
        PlayButton.IsEnabled = ok && !_running && !_updating;
        return ok;
    }

    private void GameStatusPill_Click(object sender, MouseButtonEventArgs e)
    {
        e.Handled = true; // keep the kitty torso from starting a window drag
        var missing = GameSetup.MissingInstallFiles();
        if (missing.Count > 0) ShowInstallIncomplete(missing);
        else OpenGameSetup();
    }

    private void ShowInstallIncomplete(List<string> missing)
    {
        StatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FB7185"));
        StatusText.Text = "Install incomplete: " + string.Join(", ", missing) + " missing.";
        var answer = MessageBox.Show(
            "KittyGasm-More Orgasmic is not fully installed in:\n" + CnfRoot + "\n\n" +
            "Missing:\n  " + string.Join("\n  ", missing) + "\n\n" +
            "This usually means only CnfLauncher.exe or the update zip was copied here, without the full package. " +
            "(The launcher uses its own folder when it has a bin\\launch.ps1 next to it, otherwise %LOCALAPPDATA%\\CNF-Larp.)\n\n" +
            "To fix it: download KittyGasm-More-Orgasmic-vX.Y.Z-FULL.zip from the latest release, extract it, " +
            "and start CnfLauncher.exe from the extracted CNF-Larp folder.\n\n" +
            "Open the download page now?",
            "KittyGasm-More Orgasmic — Install Incomplete",
            MessageBoxButton.YesNo,
            MessageBoxImage.Warning);
        if (answer == MessageBoxResult.Yes)
        {
            try { Process.Start(new ProcessStartInfo(Updater.ReleasesPageUrl + "/latest") { UseShellExecute = true }); } catch { }
        }
    }

    /// <summary>Cached pipelines below which the cache counts as cold (the whole game has about 83,600).</summary>
    private const int WarmPipelineCount = 20_000;

    /// <summary>
    /// True while the pipeline cache is still being built: fewer than <see cref="WarmPipelineCount"/> blobs in the
    /// newest cache\pipelines\blobs-* folder. A driver or translator change starts a new folder, so it is cold again.
    /// </summary>
    internal static bool IsPipelineCacheCold(out int cached)
    {
        cached = 0;
        try
        {
            var dir = new DirectoryInfo(Path.Combine(CnfRoot, "cache", "pipelines"));
            if (!dir.Exists) return true;
            var newest = dir.GetDirectories("blobs-*").OrderByDescending(d => d.CreationTimeUtc).FirstOrDefault();
            if (newest == null) return true;
            foreach (var _ in Directory.EnumerateFiles(newest.FullName, "*", SearchOption.AllDirectories))
            {
                if (++cached >= WarmPipelineCount) return false;
            }
            return true;
        }
        catch
        {
            return false; // unknown: keep larp's own default (E-core placement)
        }
    }

    /// <summary>The message of a PowerShell error as written to stderr, without its "At line" / "+ ..." detail.</summary>
    private static string? FirstPowerShellError(string? stderr)
    {
        if (string.IsNullOrWhiteSpace(stderr)) return null;
        var lines = new List<string>();
        foreach (var raw in stderr.Replace("\r\n", "\n").Split('\n'))
        {
            var t = raw.Trim();
            if (t.Length == 0) { if (lines.Count > 0) break; continue; }
            if (t.StartsWith("At ", StringComparison.Ordinal) || t.StartsWith("+", StringComparison.Ordinal)) break;
            lines.Add(t);
            if (lines.Count == 4) break;
        }
        var msg = string.Join(" ", lines);
        // "C:\path\launch.ps1 : message" -> "message"
        var cut = msg.IndexOf(".ps1 : ", StringComparison.OrdinalIgnoreCase);
        if (cut > 0) msg = msg[(cut + 7)..];
        return msg.Length > 600 ? msg[..600] + "…" : msg;
    }

    private bool OpenGameSetup()
    {
        if (_running || _updating) return false;
        var dlg = new GameSetupWindow(GameSetup.Load(), fromLauncher: true) { Owner = this, WindowStartupLocation = WindowStartupLocation.CenterOwner };
        var saved = dlg.ShowDialog() == true;
        var ok = RefreshGameStatus();
        if (saved)
        {
            StatusText.Foreground = (Brush)FindResource(ok ? "AccentGreen" : "TextMuted");
            StatusText.Text = ok ? "✓ Game folder & executable saved." : "Game paths saved, but the game was not found.";
        }
        return ok;
    }

    private void UpscalerBox_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (!_loading) UpdateFrameGenEnabled();
    }

    private void UpdateFrameGenEnabled()
    {
        var tag = SelectedTag(UpscalerBox);
        var isOff = tag.StartsWith("off:", StringComparison.OrdinalIgnoreCase);
        FrameGenBox.IsEnabled = !isOff;
        if (isOff) SelectTag(FrameGenBox, "off", "off");
        RefreshFsrNotice();
    }

    private void FrameGenBox_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_loading) return;
        RefreshFsrNotice();
        RefreshDlssPill();
    }

    // ---- AMD FSR files (bin\fsr) -------------------------------------------------------------------------------
    // The package does not carry AMD's FidelityFX DLLs. Without them an FSR choice silently runs the game's own
    // upscaler, so the launcher says so and offers the same verified download configure.cmd does.

    private bool _fsrDownloading;

    /// <summary>The DLSS frame generation multiplier picked ("2x" to "4x", d4r's DLSS-G host on AMD), or null.</summary>
    private string? DlssFgMultiplier()
    {
        if (UpscalerBox == null || FrameGenBox == null) return null;
        if (SelectedTag(UpscalerBox).StartsWith("off:", StringComparison.OrdinalIgnoreCase)) return null;
        return SelectedTag(FrameGenBox) switch { "dlss2x" => "2x", "dlss3x" => "3x", "dlss4x" => "4x", _ => null };
    }

    /// <summary>The Intel XeSS frame generation multiplier picked ("2" to "4"), or "0" when it is not.</summary>
    private string XessMultiplier()
    {
        if (UpscalerBox == null || FrameGenBox == null) return "0";
        if (SelectedTag(UpscalerBox).StartsWith("off:", StringComparison.OrdinalIgnoreCase)) return "0";
        return SelectedTag(FrameGenBox) switch { "xess2x" => "2", "xess3x" => "3", "xess4x" => "4", _ => "0" };
    }

    /// <summary>Where the 2.0 package keeps DLSSNR-AMD's network for larp (DLSS 5 neural rendering).</summary>
    private string NrDll => Path.Combine(CnfRoot, "bin", "dlssnr", "kgnr.dll");

    /// <summary>Where the network reads DLSS 5's model, made from the player's own nvngx_dlssnr.dll.</summary>
    private static string NrData => Path.Combine(CnfRoot, "bin", "dlssnr", "dlssnr-amd");

    /// <summary>DLSSNR-AMD's settings file; its [DlssNr] WorkingScale is the size the network works at.</summary>
    private static string NrIni => Path.Combine(CnfRoot, "bin", "dlssnr", "dlssnr-amd.ini");

    private static readonly Regex NrWorkingScaleLine = new(@"^(\s*WorkingScale\s*=)[^\r\n]*", RegexOptions.Multiline);

    private static double ReadNrWorkingScale()
    {
        try
        {
            var m = NrWorkingScaleLine.Match(File.Exists(NrIni) ? File.ReadAllText(NrIni) : "");
            if (m.Success && double.TryParse(m.Value[m.Groups[1].Length..].Trim(), NumberStyles.Float, CultureInfo.InvariantCulture, out var v)) return v;
        }
        catch (IOException) { }
        return 1.0;
    }

    /// <summary>The picker's step nearest a WorkingScale.</summary>
    private static string NrScaleTag(double v) => v < 0.375 ? "0.25" : v < 0.625 ? "0.5" : v < 0.875 ? "0.75" : "1";

    private static void WriteNrWorkingScale(string tag)
    {
        if (!File.Exists(NrIni) || !double.TryParse(tag, NumberStyles.Float, CultureInfo.InvariantCulture, out var v)) return;
        var text = File.ReadAllText(NrIni);
        var m = NrWorkingScaleLine.Match(text);
        if (!m.Success) return;
        var line = m.Groups[1].Value + v.ToString("0.000", CultureInfo.InvariantCulture);
        if (line == m.Value) return;
        File.WriteAllText(NrIni, text[..m.Index] + line + text[(m.Index + m.Length)..], new UTF8Encoding(false));
    }

    /// <summary>DLSSNR-AMD's model extractor: nvngx_dlssnr.dll in, dlssnr.bin / dlssnr-small.bin out.</summary>
    private static string NrExtractor => Path.Combine(CnfRoot, "bin", "dlssnr", "model-tools", "dlssnr_extract_model.exe");

    /// <summary>Whether DLSS 5's model is there (the new model, or the old one the network falls back to).</summary>
    private static bool NrModelPresent() =>
        File.Exists(Path.Combine(NrData, "dlssnr-small.bin")) || File.Exists(Path.Combine(NrData, "dlssnr.bin"));

    private void RefreshDlssPill()
    {
        if (DlssButton == null) return;
        var nrActive = _nrEnabled && File.Exists(NrDll) && NrModelPresent();
        var rrActive = _rrMode != "off" && !string.IsNullOrEmpty(_rrMode);
        var parts = new List<string>();
        if (nrActive) parts.Add("NR");
        else if (_nrEnabled) parts.Add("NR!");
        if (_wrongGpuSr) parts.Add("M");
        if (SelectedTag(FrameGenBox).StartsWith("dlss", StringComparison.Ordinal)) parts.Add("FG");
        if (rrActive)
        {
            parts.Add(_rrMode switch
            {
                "fsr" => "FSR-RR",
                "wronggpu" => "WG-RR",
                _ => "RR",
            });
        }

        if (parts.Count > 0)
        {
            var summary = string.Join("+", parts);
            DlssButton.Content = summary.Length <= 8 ? "✦ DLSS · " + summary : $"✦ DLSS ({parts.Count})";
            DlssButton.ToolTip = "Active DLSS / AMD ML features: " + string.Join(", ", parts);
            DlssButton.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#E9D5FF"));
            DlssButton.Background = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#311F54"));
            DlssButton.BorderBrush = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#A855F7"));
        }
        else
        {
            DlssButton.Content = "✦ DLSS";
            DlssButton.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#D8B4FE"));
            DlssButton.Background = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#221738"));
            DlssButton.BorderBrush = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#5B3A8C"));
        }
    }

    private void DlssButton_Click(object sender, RoutedEventArgs e)
    {
        if (_running || _updating) return;
        var curFg = SelectedTag(FrameGenBox);
        var dlssFg = curFg.StartsWith("dlss", StringComparison.Ordinal) ? curFg[4..] : "off";
        var dlg = new DlssWindow(CnfRoot, _nrEnabled, _nrScale, _wrongGpuSr, _rrMode, dlssFg, _hardware?.GpuName ?? "") { Owner = this };
        if (dlg.ShowDialog() == true)
        {
            if (dlg.DlssFg is "2x" or "3x" or "4x") SelectTag(FrameGenBox, "dlss" + dlg.DlssFg, "off");
            else if (dlssFg != "off") SelectTag(FrameGenBox, "off", "off");
            _nrEnabled = dlg.NrEnabled;
            _nrScale = string.IsNullOrWhiteSpace(dlg.NrScale) ? "1" : dlg.NrScale;
            _wrongGpuSr = dlg.WrongGpuSr;
            _rrMode = string.IsNullOrWhiteSpace(dlg.RrMode) ? "off" : dlg.RrMode;
            RefreshDlssPill();
            try
            {
                SaveToDisk();
                StatusText.Foreground = (Brush)FindResource("AccentGreen");
                StatusText.Text = "✓ Saved DLSS Neural & Ray Reconstruction settings.";
            }
            catch (Exception ex)
            {
                StatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FB7185"));
                StatusText.Text = "✕ Could not save DLSS settings: " + ex.Message;
            }
        }
        else
        {
            RefreshDlssPill();
        }
    }
    /// <summary>Whether the picked settings use AMD FSR (an FSR 4 upscaler mode or FSR frame generation).</summary>
    private bool FsrWanted()
    {
        if (UpscalerBox == null || FrameGenBox == null) return false;
        var up = SelectedTag(UpscalerBox);
        if (up.StartsWith("fsr:", StringComparison.OrdinalIgnoreCase)
            || up.StartsWith("fsr3:", StringComparison.OrdinalIgnoreCase)
            || up.StartsWith("fsr4:", StringComparison.OrdinalIgnoreCase))
            return true;
        return SelectedTag(FrameGenBox) == "fsr2x" && !up.StartsWith("off:", StringComparison.OrdinalIgnoreCase);
    }

    /// <summary>Shows the warning and download button in place of the status line while FSR is picked and missing.</summary>
    private void RefreshFsrNotice()
    {
        if (FsrNotice == null) return;
        // (Not over a crash message: the Bug hint after a crash stays readable.)
        var show = _fsrDownloading
            || (!_running && _lastCrashExitCode == null && FsrWanted() && FsrLibraries.Missing(CnfRoot).Count > 0);
        // Intel XeSS frame generation picked without Intel's files: said the same way, with Intel's download.
        var xessMissing = !show && XessWantedAndMissing();
        FsrNotice.Visibility = show || xessMissing ? Visibility.Visible : Visibility.Collapsed;
        StatusText.Visibility = show || xessMissing ? Visibility.Collapsed : Visibility.Visible;
        if (xessMissing && !_fsrDownloading)
        {
            FsrNoticeText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
            FsrNoticeText.Text = "⚠ Intel XeSS isn't installed — no frame generation until it is.";
            FsrDownloadButton.Content = $"⬇ Get Intel XeSS ({XessLibraries.DownloadSize})";
            FsrDownloadButton.IsEnabled = true;
        }
        else if (show && !_fsrDownloading)
        {
            FsrNoticeText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
            FsrNoticeText.Text = "⚠ AMD FSR isn't installed — the game will use its own upscaler.";
            FsrDownloadButton.Content = $"⬇ Get AMD FSR ({FsrLibraries.DownloadSize})";
            FsrDownloadButton.IsEnabled = true;
        }
    }

    private async void FsrDownloadButton_Click(object sender, RoutedEventArgs e)
    {
        // One notice for both: AMD's files first when they are wanted and missing, then Intel's.
        if (FsrWanted() && FsrLibraries.Missing(CnfRoot).Count > 0) await DownloadFsrAsync();
        else if (XessWantedAndMissing()) await DownloadXessAsync();
    }

    /// <summary>Whether Intel XeSS frame generation is picked and its files are not in bin\xess.</summary>
    private bool XessWantedAndMissing()
        => !_running && _lastCrashExitCode == null && XessMultiplier() != "0" && XessLibraries.Missing(CnfRoot).Count > 0;

    /// <summary>Downloads Intel's XeSS frame generation files into bin\xess. True once both are there and verified.</summary>
    private async Task<bool> DownloadXessAsync()
    {
        if (_fsrDownloading) return false;
        _fsrDownloading = true;
        PlayButton.IsEnabled = false;
        FsrDownloadButton.IsEnabled = false;
        FsrNotice.Visibility = Visibility.Visible;
        StatusText.Visibility = Visibility.Collapsed;
        FsrNoticeText.Foreground = (Brush)FindResource("TextMuted");
        FsrNoticeText.Text = "Downloading Intel XeSS from Intel's GitHub… 0%";
        try
        {
            var progress = new Progress<int>(p => FsrNoticeText.Text = $"Downloading Intel XeSS from Intel's GitHub… {p}%");
            await XessLibraries.DownloadMissingAsync(CnfRoot, progress);
            _fsrDownloading = false;
            RefreshFsrNotice();
            StatusText.Foreground = (Brush)FindResource("AccentGreen");
            StatusText.Text = "✓ Intel XeSS installed (SDK 3.0.2 frame generation) — checked against Intel's files.";
            return true;
        }
        catch (Exception ex)
        {
            _fsrDownloading = false;
            RefreshFsrNotice();
            FsrNotice.Visibility = Visibility.Visible;
            StatusText.Visibility = Visibility.Collapsed;
            FsrNoticeText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FB7185"));
            FsrNoticeText.Text = "✕ Intel XeSS download failed: " + ex.Message.Split('\n')[0];
            FsrDownloadButton.Content = "↻ Try again";
            FsrDownloadButton.IsEnabled = true;
            return false;
        }
        finally
        {
            _fsrDownloading = false;
            if (!_running) RefreshGameStatus();
        }
    }

    /// <summary>Downloads AMD's FSR files into bin\fsr. True once all of them are there and verified.</summary>
    private async Task<bool> DownloadFsrAsync()
    {
        if (_fsrDownloading) return false;
        _fsrDownloading = true;
        PlayButton.IsEnabled = false;
        FsrDownloadButton.IsEnabled = false;
        RefreshFsrNotice();
        FsrNoticeText.Foreground = (Brush)FindResource("TextMuted");
        FsrNoticeText.Text = "Downloading AMD FSR from AMD's GitHub… 0%";
        try
        {
            var progress = new Progress<int>(p => FsrNoticeText.Text = $"Downloading AMD FSR from AMD's GitHub… {p}%");
            await FsrLibraries.DownloadMissingAsync(CnfRoot, progress);
            _fsrDownloading = false;
            RefreshFsrNotice();
            StatusText.Foreground = (Brush)FindResource("AccentGreen");
            StatusText.Text = "✓ AMD FSR installed (upscaler 4.1.2, frame generation 4.0.2) — checked against AMD's files.";
            return true;
        }
        catch (Exception ex)
        {
            _fsrDownloading = false;
            RefreshFsrNotice();
            FsrNoticeText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FB7185"));
            FsrNoticeText.Text = "✕ AMD FSR download failed: " + ex.Message.Split('\n')[0];
            FsrDownloadButton.Content = "↻ Try again";
            return false;
        }
        finally
        {
            _fsrDownloading = false;
            // Play's own rules again (greyed out while the game is not found, see RefreshGameStatus).
            if (!_running) RefreshGameStatus();
        }
    }

    /// <summary>
    /// Before Play: FSR picked but its files missing. Yes downloads them first, No plays on the game's own upscaler,
    /// Cancel goes back. True to go on with Play.
    /// </summary>
    private async Task<bool> EnsureFsrBeforePlayAsync()
    {
        if (!FsrWanted() || FsrLibraries.Missing(CnfRoot).Count == 0) return true;
        var answer = MessageBox.Show(
            "AMD FSR is picked in your settings, but its files aren't installed, so the game would use its own upscaler instead.\n\n" +
            $"Download AMD FSR now? ({FsrLibraries.DownloadSize}, AMD's signed files from AMD's own GitHub, checked before use)\n\n" +
            "Yes — download, then play\nNo — play without FSR\nCancel — go back",
            "KittyGasm-More Orgasmic — AMD FSR", MessageBoxButton.YesNoCancel, MessageBoxImage.Question);
        if (answer == MessageBoxResult.Cancel) return false;
        if (answer == MessageBoxResult.No) return true;
        return await DownloadFsrAsync();
    }

    private static string CorePlacementFile => Path.Combine(CnfRoot, "cpu-placement.txt");

    private string[] _corePlacementSteps = new[] { "default" };
    private CorePlacement.Cpu[]? _cpuTopology;
    private int _cpuFastCores;
    private int _cpuLowerCores;

    private string[] _pipelineThreadSteps = new[] { "2", "4", "6", "8", "" };
    private int _pipelineMaxCap = 8;

    private string SelectedPipelineThreadsTag()
    {
        var idx = Math.Clamp((int)Math.Round(PipelineThreadsSlider.Value), 0, _pipelineThreadSteps.Length - 1);
        return _pipelineThreadSteps[idx];
    }

    private void LoadPipelineThreads(string saved)
    {
        _pipelineMaxCap = Math.Clamp(Environment.ProcessorCount, 2, 32);
        var stops = new List<string>();
        foreach (var n in new[] { 2, 4, 6, 8, 10, 12, 16 })
        {
            if (n < _pipelineMaxCap) stops.Add(n.ToString());
        }
        stops.Add(""); // MAX BLAST (full burst across all logical threads, up to 32)
        _pipelineThreadSteps = stops.ToArray();
        PipelineThreadsSlider.Minimum = 0;
        PipelineThreadsSlider.Maximum = Math.Max(0, _pipelineThreadSteps.Length - 1);
        SelectPipelineThreadsTag(saved);
    }

    private void SelectPipelineThreadsTag(string tag)
    {
        var clean = (tag ?? "").Trim();
        var idx = Array.IndexOf(_pipelineThreadSteps, clean);
        if (idx < 0)
        {
            if (int.TryParse(clean, out var n))
            {
                // Snap to nearest valid stop below max, or MAX BLAST if >= maxCap.
                if (n >= _pipelineMaxCap)
                {
                    idx = _pipelineThreadSteps.Length - 1;
                }
                else
                {
                    idx = 0;
                    for (int i = 0; i < _pipelineThreadSteps.Length - 1; i++)
                    {
                        if (int.TryParse(_pipelineThreadSteps[i], out var step) && step <= n) idx = i;
                    }
                }
            }
            else
            {
                idx = _pipelineThreadSteps.Length - 1;
            }
        }
        PipelineThreadsSlider.Value = idx;
        UpdatePipelineThreadsLabel();
    }

    private void UpdatePipelineThreadsLabel()
    {
        if (PipelineThreadsValueText == null || PipelineFlameIcon == null || PipelineThreadsCard == null) return;
        var tag = SelectedPipelineThreadsTag();
        if (string.IsNullOrEmpty(tag))
        {
            PipelineFlameIcon.Visibility = Visibility.Visible;
            PipelineThreadsValueText.Text = $"MAX BLAST ({_pipelineMaxCap})";
            PipelineThreadsValueText.FontWeight = FontWeights.ExtraBold;
            PipelineThreadsValueText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FF6B2B"));
            PipelineThreadsCard.Background = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#281812"));
            PipelineThreadsCard.BorderBrush = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#F97316"));
        }
        else
        {
            PipelineFlameIcon.Visibility = Visibility.Collapsed;
            PipelineThreadsValueText.Text = $"{tag} Threads";
            PipelineThreadsValueText.FontWeight = FontWeights.SemiBold;
            PipelineThreadsValueText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
            PipelineThreadsCard.Background = (Brush)FindResource("BgControl");
            PipelineThreadsCard.BorderBrush = (Brush)FindResource("BorderSubtle");
        }
    }

    private void PipelineThreadsSlider_ValueChanged(object sender, RoutedPropertyChangedEventArgs<double> e)
    {
        if (!IsLoaded) return;
        UpdatePipelineThreadsLabel();
        TryAutoSave();
    }

    private string SelectedCorePlacementTag()
    {
        var idx = Math.Clamp((int)Math.Round(CorePlacementSlider.Value), 0, _corePlacementSteps.Length - 1);
        return _corePlacementSteps[idx];
    }

    private void SelectCorePlacementTag(string tag)
    {
        var idx = Array.IndexOf(_corePlacementSteps, tag);
        if (idx < 0) idx = 0;
        CorePlacementSlider.Value = idx;
        UpdateCorePlacementLabel();
    }

    private void UpdateCorePlacementLabel()
    {
        UpdateCorePlacementValueText();
        // Above Default the async compute is On, experimentally, where this PC can run it.
        if (CorePlacementValueText != null && SelectedCorePlacementTag() != "default" && AsyncComputeOn())
            CorePlacementValueText.Text = "On · " + CorePlacementValueText.Text;
        UpdateAsyncComputeState();
    }

    /// <summary>Why async compute is locked off on this PC (from the hardware scan), or null if it can run.</summary>
    private string? AsyncComputeLockedReason() =>
        HardwareAdvisor.AsyncComputeUnsupportedReason(_hardware, _cpuFastCores, _cpuLowerCores);

    /// <summary>Async compute is on only where the PC supports it and CPU CORES is off its default position.</summary>
    private bool AsyncComputeOn() =>
        _corePlacementSteps.Length > 0 && AsyncComputeLockedReason() == null && SelectedCorePlacementTag() != "default";

    private void UpdateAsyncComputeState()
    {
        if (AsyncComputeStatusText == null) return;
        var locked = AsyncComputeLockedReason();
        if (locked != null)
        {
            AsyncComputeStatusText.Text = "Async compute: locked off. " + locked + ".";
            AsyncComputeStatusText.Foreground = (Brush)FindResource("TextMuted");
            AsyncComputeStatusText.Opacity = 0.55;
        }
        else if (AsyncComputeOn())
        {
            AsyncComputeStatusText.Text = "Async compute: on";
            AsyncComputeStatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
            AsyncComputeStatusText.Opacity = 1;
        }
        else
        {
            AsyncComputeStatusText.Text = "Async compute: off (on at any other position)";
            AsyncComputeStatusText.Foreground = (Brush)FindResource("TextMuted");
            AsyncComputeStatusText.Opacity = 1;
        }
    }

    private void UpdateCorePlacementValueText()
    {
        if (CorePlacementValueText == null) return;
        var tag = SelectedCorePlacementTag();
        if (tag == "default")
        {
            if (_cpuLowerCores > 0)
                CorePlacementValueText.Text = $"Off · {_cpuFastCores}P | {_cpuLowerCores}E bg";
            else if (_hardware is { IsX3d: true, L3DomainCount: >= 2 })
                CorePlacementValueText.Text = "Off · 3D V-Cache CCD";
            else if (_hardware is { IsX3d: true })
                CorePlacementValueText.Text = "Off · 3D V-Cache";
            else if (_hardware is { IsSymmetricMultiCcd: true })
                CorePlacementValueText.Text = "Off · both CCDs";
            else
                CorePlacementValueText.Text = "Off (Game Default)";
            CorePlacementValueText.Foreground = (Brush)FindResource("TextMuted");
            return;
        }

        CorePlacementValueText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
        if (tag == "ccd")
        {
            CorePlacementValueText.Text = "1st CCD Only (Cache)";
            return;
        }

        if (_cpuTopology != null && int.TryParse(tag, out var percent))
        {
            if (_cpuLowerCores == 0)
            {
                CorePlacementValueText.Text = $"All {_cpuFastCores} Cores (Free)";
            }
            else if (percent >= 100)
            {
                CorePlacementValueText.Text = $"All {_cpuFastCores + _cpuLowerCores} (Free)";
            }
            else
            {
                var extra = (_cpuLowerCores * percent + 99) / 100;
                if (_cpuLowerCores > 1) extra = Math.Clamp(extra, 1, _cpuLowerCores - 1);
                var bg = _cpuLowerCores - extra;
                CorePlacementValueText.Text = bg > 0
                    ? $"{_cpuFastCores}P+{extra}E | {bg}E bg"
                    : $"{_cpuFastCores}P+{extra}E";
            }
        }
        else
        {
            CorePlacementValueText.Text = tag + "% E";
        }
    }

    private void CorePlacementSlider_ValueChanged(object sender, RoutedPropertyChangedEventArgs<double> e)
    {
        if (!IsLoaded) return;
        UpdateCorePlacementLabel();
        TryAutoSave();
    }

    private void LoadCorePlacement()
    {
        try
        {
            _cpuTopology = CorePlacement.Read();
            _cpuFastCores = CorePlacement.Physical(CorePlacement.Select(_cpuTopology, 0));
            _cpuLowerCores = CorePlacement.Physical(_cpuTopology) - _cpuFastCores;
            _corePlacementSteps = _cpuLowerCores > 0
                ? new[] { "default", "25", "50", "75", "100" }
                : (_hardware is { IsSymmetricMultiCcd: true }
                    ? new[] { "default", "ccd", "100" }
                    : new[] { "default", "100" });
            CorePlacementSlider.Minimum = 0;
            CorePlacementSlider.Maximum = _corePlacementSteps.Length - 1;
            CorePlacementSlider.IsEnabled = _corePlacementSteps.Length > 1;
        }
        catch (Exception ex)
        {
            _cpuTopology = null;
            _cpuFastCores = 0;
            _cpuLowerCores = 0;
            _corePlacementSteps = new[] { "default" };
            CorePlacementSlider.Minimum = 0;
            CorePlacementSlider.Maximum = 0;
            CorePlacementSlider.IsEnabled = false;
            CorePlacementSlider.ToolTip = "Windows CPU topology unavailable: " + ex.Message;
        }
        var saved = File.Exists(CorePlacementFile) ? File.ReadAllText(CorePlacementFile).Trim() : "default";
        SelectCorePlacementTag(saved);
    }

    private bool _resetSyncIntervalOnNextSave;

    private void SaveToDisk()
    {
        var utf8 = new UTF8Encoding(false);

        var coreTag = _corePlacementSteps.Length > 0 ? SelectedCorePlacementTag() : "default";
        SaveProfileState();
        if (_corePlacementSteps.Length > 0)
            File.WriteAllText(CorePlacementFile, coreTag, utf8);

        var upTag = SelectedTag(UpscalerBox);
        var fsrVersionOverride = upTag.StartsWith("fsr3:", StringComparison.OrdinalIgnoreCase)
            ? "3.1"
            : upTag.StartsWith("fsr4:", StringComparison.OrdinalIgnoreCase)
                ? "4"
                : "";

        // 0. Normalize legacy options.ini frame_rate/resolution overrides so settings.ini & F10 always take effect.
        if (File.Exists(OptionsIni))
        {
            try
            {
                var optText = File.ReadAllText(OptionsIni);
                var updatedOpt = Regex.Replace(optText, @"^(frame_rate\s*=\s*)(?!default\s*$).+$", "${1}default", RegexOptions.Multiline | RegexOptions.IgnoreCase);
                updatedOpt = Regex.Replace(updatedOpt, @"^(resolution\s*=\s*)(?!default\s*$).+$", "${1}default", RegexOptions.Multiline | RegexOptions.IgnoreCase);
                if (updatedOpt != optText)
                    File.WriteAllText(OptionsIni, updatedOpt, utf8);
            }
            catch { }
        }

        // 1. Update launch.ps1
        if (File.Exists(LaunchPs1))
        {
            var text = File.ReadAllText(LaunchPs1);
            text = SetPsEnv(text, "LARP_DISPLAY_MODE", SelectedTag(DisplayModeBox));
            text = SetPsEnv(text, "LARP_CONTROLS", SelectedTag(ControlsBox));
            text = SetPsEnv(text, "LARP_SKIP_INTRO", SkipIntroCheck.IsChecked == true ? "1" : "0");
            var (dsWorkers, dsPrio) = ResolveStreamingPreset(SelectedTag(StreamingBox));
            text = SetPsEnv(text, "LARP_DSTORAGE_WORKERS", dsWorkers);
            text = SetPsEnv(text, "LARP_DSTORAGE_PRIORITY", dsPrio);
            text = SetPsEnv(text, "LARP_PRELOAD_THREADS", SelectedPipelineThreadsTag());
            // Strip legacy Codex CNF_TEST_FREE_CPU_PLACEMENT conditional block & stale LARP_ONE_QUEUE='1' troubleshooting flag.
            text = Regex.Replace(
                text,
                @"^\s*if\s*\(\$env:CNF_TEST_FREE_CPU_PLACEMENT[^\r\n]*\{\r?\n[\s\S]*?^\s*\}\r?\n?",
                "",
                RegexOptions.Multiline | RegexOptions.IgnoreCase);
            text = Regex.Replace(
                text,
                @"^\s*\$env:LARP_ONE_QUEUE\s*=\s*['""]1['""][^\r\n]*\r?\n?",
                "",
                RegexOptions.Multiline | RegexOptions.IgnoreCase);
            // Native disjoint CPU core split inside larp (no Job Object hiding cores from DirectStorage):
            // Streaming Workers always sees all system cores; E-cores split cleanly between game/async & background.
            var (larpCores, eShare) = coreTag switch
            {
                "100" => ("free", "0"),
                "ccd" => ("ccd", "0"),
                "25" or "50" or "75" => ("fast", coreTag),
                _ => ("fast", "0"),
            };
            text = SetPsEnv(text, "LARP_CORES", larpCores);
            text = SetPsEnv(text, "LARP_CORES_E_SHARE", eShare);
            text = SetPsEnv(text, "LARP_FSR_VERSION", fsrVersionOverride);
            text = SetPsEnv(text, "LARP_ANTILAG2", SelectedTag(AntiLagBox) == "1" ? "1" : "0");
            text = SetPsEnv(text, "LARP_ASYNC_COMPUTE", AsyncComputeOn() ? "1" : "0");
            text = SetPsEnv(text, "MIMALLOC_PURGE_DELAY", MemoryTuning.MimallocPurgeDelay(_hardware));
            // Low RAM mode is gone: put back the cap it used to lower.
            if ((ReadPsEnv(text, "LARP_KEEP_DRAWN_PIPELINES") ?? "").Trim() == "1000")
                text = SetPsEnv(text, "LARP_KEEP_DRAWN_PIPELINES", MemoryTuning.DefaultKeepDrawn);
            text = SetPsEnv(text, "LARP_HDR", HdrCheck.IsChecked == true ? "1" : "0");
            text = SetPsEnv(text, "LARP_SAVES_DIR", _customSavesDir);
            text = SetPsEnv(text, "LARP_XESS_FG", XessMultiplier());
            text = SetPsEnv(text, "LARP_DLSSG", DlssFgMultiplier() != null ? "1" : "0");
            text = SetPsEnv(text, "LARP_NR", _nrEnabled && File.Exists(NrDll) && NrModelPresent() ? NrDll : "");
            // Earlier releases' 500, 800, or auto values normalize to 2343.
            if (ReadPsEnv(text, "LARP_KEEP_DRAWN_PIPELINES") is "500" or "800" or "auto") text = SetPsEnv(text, "LARP_KEEP_DRAWN_PIPELINES", "2343");
            // Ensure v2.0.2/v2.1.0 launch.ps1 fixes reach users updating from earlier releases (where launch.ps1 is preserved).
            if (ReadPsEnv(text, "LARP_APU_AHEAD") == null) text = SetPsEnv(text, "LARP_APU_AHEAD", "1");
            // Remove legacy LARP_F16_SHORT='1' (dx.op.legacyF32ToF16 can cause occasional visual/video glitches on RDNA 4).
            text = Regex.Replace(
                text,
                @"^\s*(?:#[^\r\n]*half-precision[^\r\n]*\r?\n)?\s*\$env:LARP_F16_SHORT\s*=\s*['""]1['""][^\r\n]*\r?\n?",
                "",
                RegexOptions.Multiline | RegexOptions.IgnoreCase);
            if (ReadPsEnv(text, "NR_VRAM_RESERVE_MB") == null) text = SetPsEnv(text, "NR_VRAM_RESERVE_MB", "256");
            if (ReadPsEnv(text, "NR_VRAM_LOW_MB") == null) text = SetPsEnv(text, "NR_VRAM_LOW_MB", "128");
            // Migrate legacy LARP_OWNED -> LARP_LICENSES (xstore.rs reads LARP_LICENSES for options.ini add-ons).
            text = Regex.Replace(
                text,
                @"\$env:LARP_OWNED\b",
                "$$env:LARP_LICENSES",
                RegexOptions.IgnoreCase);
            // Gate legacy unconditional --card-budget 11264 behind LARP_NR so 16 GB+ GPUs aren't starved when DLSS 5 is off.
            text = Regex.Replace(
                text,
                @"^(\s*)\$args_\s*\+=\s*@\('--card-budget',\s*'11264'\)",
                "$1if ($$env:LARP_NR) { $$args_ += @('--card-budget', '11264') }",
                RegexOptions.Multiline);
            // Past 2x off Intel's cards Intel's own checks are patched in memory (LARP_XESS_UNLOCK): only then.
            var xessUnlock = XessMultiplier() is "3" or "4" && _hardware?.Vendor != GpuVendor.Intel;
            text = SetPsEnv(text, "LARP_XESS_UNLOCK", xessUnlock ? "1" : "0");
            // Remove legacy LARP_WORKER_PLACEMENT overrides ('off'/'on') so larp uses its built-in default:
            // pipeline compile workers already burst across all cores, while DirectStorage/shadow/reaper stay on
            // E-cores on hybrid Intel CPUs. Preserve an explicit user-set 'always' if present.
            text = Regex.Replace(
                text,
                @"^\s*Set-Item\s+-Path\s+Env:LARP_WORKER_PLACEMENT\s+-Value\s+['""](?:off|on)['""][^\r\n]*\r?\n?",
                "",
                RegexOptions.Multiline | RegexOptions.IgnoreCase);
            text = Regex.Replace(
                text,
                @"^\s*\$env:LARP_WORKER_PLACEMENT\s*=\s*['""](?:off|on)['""][^\r\n]*\r?\n?",
                "",
                RegexOptions.Multiline | RegexOptions.IgnoreCase);
            File.WriteAllText(LaunchPs1, text, utf8);
        }

        // 1b. DLSS 5 scale (KittyGasm 2.0): WorkingScale in DLSSNR-AMD's own settings file.
        WriteNrWorkingScale(_nrScale);

        // 2. Update settings.ini (preserving comments and untouched options)
        Directory.CreateDirectory(TitleDataDir);
        var ini = File.Exists(SettingsIni) ? File.ReadAllText(SettingsIni) : "";
        ini = SetIniValue(ini, "picture", "resolution", SelectedTag(ResolutionBox));
        ini = SetIniValue(ini, "picture", "frame_rate", SelectedTag(FrameRateBox));

        if (upTag.StartsWith("fsr:", StringComparison.OrdinalIgnoreCase)
            || upTag.StartsWith("fsr3:", StringComparison.OrdinalIgnoreCase)
            || upTag.StartsWith("fsr4:", StringComparison.OrdinalIgnoreCase)
            || upTag.StartsWith("dlss:", StringComparison.OrdinalIgnoreCase))
        {
            var colon = upTag.IndexOf(':');
            var rawEngine = upTag[..colon].ToLowerInvariant();
            var engine = rawEngine is "fsr3" or "fsr4" ? "fsr" : rawEngine;
            var mode = upTag[(colon + 1)..];
            ini = SetIniValue(ini, "picture", "upscaler", engine);
            ini = SetIniValue(ini, "picture", "upscaler_mode", mode);
            ini = SetIniValue(ini, "picture", "taa", "default");
        }
        else
        {
            var scale = upTag.Contains(':') ? upTag[(upTag.IndexOf(':') + 1)..] : "1/1";
            ini = SetIniValue(ini, "picture", "upscaler", "off");
            ini = SetIniValue(ini, "picture", "scaling_mode", scale);
            ini = SetIniValue(ini, "picture", "taa", "1");
        }

        var fgTag = SelectedTag(FrameGenBox);
        if (DlssFgMultiplier() is { } dlssMult)
        {
            ini = SetIniValue(ini, "picture", "frame_generation", dlssMult);
            ini = SetIniValue(ini, "picture", "frame_generator", "dlss");
        }
        else if (fgTag == "fsr2x" && !upTag.StartsWith("off:", StringComparison.OrdinalIgnoreCase))
        {
            ini = SetIniValue(ini, "picture", "frame_generation", "2x");
            ini = SetIniValue(ini, "picture", "frame_generator", "fsr");
        }
        else
        {
            ini = SetIniValue(ini, "picture", "frame_generation", "off");
            ini = SetIniValue(ini, "picture", "frame_generator", "default");
        }

        ini = SetIniValue(ini, "picture", "hdr", HdrCheck.IsChecked == true ? "on" : "off");
        ini = SetIniValue(ini, "picture", "ray_reconstruction", _rrMode);
        ini = SetIniValue(ini, "picture", "wronggpu_sr", _wrongGpuSr ? "on" : "off");
        if (_resetSyncIntervalOnNextSave)
        {
            ini = SetIniValue(ini, "picture", "sync_interval", "default");
            _resetSyncIntervalOnNextSave = false;
        }
        // Default depth_of_field to off (avoids blurriness) unless the user explicitly picked on/off in F10/settings.ini.
        if (!Regex.IsMatch(ini, @"^\s*depth_of_field\s*=\s*(?:on|off|1|0)\b", RegexOptions.Multiline | RegexOptions.IgnoreCase))
            ini = SetIniValue(ini, "picture", "depth_of_field", "off");
        ini = RemoveIniSection(ini, "menu");

        var tmp = SettingsIni + ".new";
        File.WriteAllText(tmp, ini, utf8);
        File.Move(tmp, SettingsIni, overwrite: true);

        // 3. Update menu_style.ini (menu options read by larp_hle::settings::menu_value; F10 overlay opacity `see` stays preserved)
        var menu = ParseIni(MenuIni);
        menu["console"] = SelectedConsole();
        var xessMult = XessMultiplier();
        menu["xess_fg"] = xessMult is "2" or "3" or "4" ? xessMult : "0";
        var preload = SelectedPipelineThreadsTag();
        menu["preload_threads"] = string.IsNullOrEmpty(preload) ? "default" : preload;
        menu["display_mode"] = SelectedTag(DisplayModeBox);
        var ctrlMenu = SelectedTag(ControlsBox) switch
        {
            "mnk" => "mnk",
            "controller" or "pad" => "pad",
            _ => "default",
        };
        menu["controls"] = ctrlMenu;
        menu.Remove("style");
        var sb = new StringBuilder();
        foreach (var kv in menu.OrderBy(k => k.Key, StringComparer.Ordinal))
            sb.Append(kv.Key).Append(" = ").Append(kv.Value).Append('\n');
        File.WriteAllText(MenuIni, sb.ToString(), utf8);
    }

    /// <summary>Whether bin\launch.ps1 takes -Prepare (one from before it only starts the game).</summary>
    private static bool LaunchScriptSupportsPrepare()
    {
        try
        {
            return File.Exists(LaunchPs1)
                && File.ReadAllText(LaunchPs1).Contains("[switch]$Prepare", StringComparison.Ordinal);
        }
        catch (IOException)
        {
            return false;
        }
    }

    /// <summary>
    /// Runs <c>launch.ps1 -Prepare</c> (larp prepare, with the run's switches) behind the pill until it
    /// ends. Never stops Play: whatever happens, the game starts after it.
    /// </summary>
    private async Task RunPrepareAsync(string gameExeArg)
    {
        var log = Path.Combine(CnfRoot, "logs", "prepare.log");
        var tag = SelectedPipelineThreadsTag();
        var threads = string.IsNullOrEmpty(tag) ? $"MAX BLAST ({_pipelineMaxCap} threads)" : $"{tag} threads";
        PreparePill? pill = null;
        try
        {
            if (File.Exists(log)) File.Delete(log);
            var psi = new ProcessStartInfo
            {
                FileName = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.System), @"WindowsPowerShell\v1.0\powershell.exe"),
                Arguments = $"-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{LaunchPs1}\" -Prepare" + gameExeArg,
                WorkingDirectory = CnfRoot,
                UseShellExecute = false,
                CreateNoWindow = true,
            };
            using var proc = Process.Start(psi);
            if (proc == null) return;
            pill = new PreparePill(this, threads);
            pill.Show();
            StatusText.Foreground = (Brush)FindResource("TextMuted");
            StatusText.Text = $"Preparing shaders with {threads} before GTA VI starts…";
            var exited = proc.WaitForExitAsync();
            while (!exited.IsCompleted)
            {
                await Task.WhenAny(exited, Task.Delay(300));
                pill.ShowProgressFrom(log);
            }
            if (proc.ExitCode != 0)
            {
                StatusText.Text = "Shader preparation stopped early (logs\\prepare.log); starting GTA VI anyway…";
            }
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            StatusText.Text = "Shader preparation skipped (" + ex.Message.Split('\n')[0] + "); starting GTA VI…";
        }
        finally
        {
            pill?.Close();
        }
    }

    private async void PlayButton_Click(object sender, RoutedEventArgs e)
    {
        if (_running || _updating) return;

        // Without the package's own scripts and larp.exe nothing can start: explain instead of failing silently.
        var missingFiles = GameSetup.MissingInstallFiles();
        if (missingFiles.Count > 0)
        {
            RefreshGameStatus();
            ShowInstallIncomplete(missingFiles);
            return;
        }

        // The game may have moved since the launcher opened: ask again instead of failing inside launch.ps1.
        if (!RefreshGameStatus() && !OpenGameSetup()) return;
        var game = GameSetup.Load();

        // FSR picked without AMD's files: offer the download instead of silently running the game's own upscaler.
        if (!await EnsureFsrBeforePlayAsync()) return;

        // DLSS 5 enabled without model: prompt the DLSS popup or run with DLSS 5 off.
        if (_nrEnabled && (!File.Exists(NrDll) || !NrModelPresent()))
        {
            _nrEnabled = false;
            RefreshDlssPill();
            StatusText.Text = "DLSS 5 Neural Rendering is off (open ✦ DLSS to finish extracting its model).";
        }

        // DLSS Frame Generation guard: disable cleanly if not set up, or self-heal the older crashing d4r host on Play.
        if (DlssFgMultiplier() != null)
        {
            var arch = DlssgLibraries.ArchFor(_hardware?.GpuName ?? "");
            if (!DlssgLibraries.IsReady(CnfRoot, arch))
            {
                SelectTag(FrameGenBox, "off", "off");
                RefreshDlssPill();
                StatusText.Text = "DLSS Frame Generation is off (open ✦ DLSS to finish setting up d4r DLSS-G).";
            }
            else if (!DlssgLibraries.HasPatchedHost(CnfRoot))
            {
                PlayButton.IsEnabled = false;
                StatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#38BDF8"));
                StatusText.Text = "Updating d4r DLSS-G host for AMD stability (0.6 MB)…";
                try
                {
                    await DlssgLibraries.ApplyHostFixAsync(CnfRoot,
                        new Progress<int>(p => StatusText.Text = $"Updating d4r DLSS-G host for AMD stability… {p}%"));
                    StatusText.Foreground = (Brush)FindResource("AccentGreen");
                    StatusText.Text = "✓ d4r DLSS-G host updated — launching GTA VI…";
                }
                catch (Exception ex)
                {
                    StatusText.Foreground = (Brush)FindResource("TextMuted");
                    StatusText.Text = "d4r DLSS-G host update skipped (" + ex.Message.Split('\n')[0] + "); launching anyway…";
                }
                finally
                {
                    PlayButton.IsEnabled = true;
                }
            }
        }

        try
        {
            SaveToDisk();
        }
        catch (Exception ex)
        {
            MessageBox.Show("Could not save settings: " + ex.Message, "KittyGasm-More Orgasmic", MessageBoxButton.OK, MessageBoxImage.Error);
            return;
        }

        _running = true;
        _lastCrashExitCode = null;
        QuitButton.ToolTip = "Close the game";
        PlayButton.IsEnabled = false;
        UpdateButton.IsEnabled = false;
        VersionsButton.IsEnabled = false;
        BugButton.IsEnabled = false;
        AutoConfigButton.IsEnabled = false;
        DlssButton.IsEnabled = false;
        PlayButton.Content = "Running GTA VI…";
        RefreshFsrNotice();
        RefreshDlssPill();
        StatusText.Foreground = (Brush)FindResource("TextMuted");
        StatusText.Text = IsPipelineCacheCold(out var cachedPipelines)
            ? $"Game is running. Building the shader cache with all CPU cores ({cachedPipelines:N0} of ~{WarmPipelineCount:N0} pipelines) — the first runs stutter more."
            : "Game is running. Press F10 in-game for settings, Restart game, or Quit game.";

        var isSeriesS = SelectedConsole() == "series-s";
        var keepIntro = SkipIntroCheck.IsChecked != true;
        var gameExeArg = GameSetup.EnsureLaunchScriptSupportsGameExe() ? $" -GameExe \"{game.GameExe}\"" : "";
        var psArgs = $"-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{LaunchPs1}\""
            + (isSeriesS ? " -SeriesS" : "")
            + (keepIntro ? " -Intro" : "")
            + gameExeArg;

        // Every shader translated and its pipeline compiled before the game starts (larp prepare),
        // at the MAX BLAST slider's threads; returns at once when nothing it was done for changed.
        if (LaunchScriptSupportsPrepare())
        {
            PlayButton.Content = "Preparing shaders…";
            await RunPrepareAsync(gameExeArg);
            PlayButton.Content = "Running GTA VI…";
        }

        int? crashCode = null;
        string? launchError = null;
        try
        {
            var psi = new ProcessStartInfo
            {
                FileName = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.System), @"WindowsPowerShell\v1.0\powershell.exe"),
                Arguments = psArgs,
                WorkingDirectory = CnfRoot,
                UseShellExecute = false,
                CreateNoWindow = true,
                // launch.ps1 throws a readable message (bad options.ini line, game not found, ...) when it
                // cannot start the game; without this it went nowhere and Play looked like it did nothing.
                RedirectStandardError = true
            };

            _clockTick?.Pause(this);
            WindowState = WindowState.Minimized;

            var launchedAt = DateTime.Now.AddSeconds(-2);
            int exitCode = 0;
            Task<string>? stderrTask = null;
            using var proc = Process.Start(psi);
            if (proc != null)
            {
                stderrTask = proc.StandardError.ReadToEndAsync();
                await proc.WaitForExitAsync();
                exitCode = proc.ExitCode;
            }

            // If the user triggered F10 -> Restart, a newly spawned larp.exe may still be running.
            await Task.Delay(1200);
            while (Process.GetProcessesByName("larp").Length > 0)
            {
                await Task.Delay(1500);
            }

            // launch.ps1 writes logs\play.log only once larp.exe starts. A failure with no fresh play.log
            // means the game never started: show launch.ps1's own message, not a stale crash code.
            var gameStarted = File.Exists(PlayLog) && File.GetLastWriteTime(PlayLog) >= launchedAt;
            if (exitCode != 0 && !gameStarted)
            {
                string? stderr = null;
                if (stderrTask != null && await Task.WhenAny(stderrTask, Task.Delay(2000)) == stderrTask)
                {
                    stderr = stderrTask.Result;
                }
                launchError = FirstPowerShellError(stderr) ?? $"launch.ps1 stopped with exit code {exitCode}.";
            }
            else
            {
                var titleCode = BugReporter.TryReadTitleExitCode(PlayLog);
                if (titleCode is int c && c != 0)
                {
                    crashCode = c;
                }
            }
        }
        catch (Exception ex)
        {
            MessageBox.Show("Failed to launch KittyGasm-More Orgasmic: " + ex.Message, "KittyGasm-More Orgasmic", MessageBoxButton.OK, MessageBoxImage.Error);
        }
        finally
        {
            _running = false;
            QuitButton.IsEnabled = true;
            _lastCrashExitCode = crashCode;
            PlayButton.Content = "▶   Play GTA VI";
            LoadFromDisk();
            UpdateButton.IsEnabled = !_updating;
            VersionsButton.IsEnabled = !_updating;
            BugButton.IsEnabled = true;
            AutoConfigButton.IsEnabled = true;
            DlssButton.IsEnabled = true;
            WindowState = WindowState.Normal;
            Activate();
            _clockTick?.Resume(this);
            if (launchError != null)
            {
                StatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FB7185"));
                StatusText.Text = "The game did not start: " + launchError;
            }
            else if (crashCode is int code)
            {
                StatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
                StatusText.Text = $"Game exited unexpectedly ({BugReporter.FormatExitCode(code)}) — click Bug to package redacted logs.";
            }
            else
            {
                StatusText.Foreground = (Brush)FindResource("TextMuted");
                StatusText.Text = "Game exited. Ready to launch again.";
            }
        }

        if (launchError != null)
        {
            MessageBox.Show(
                "The game did not start.\n\n" + launchError + "\n\n" +
                "Install folder: " + CnfRoot + "\n" +
                "Settings like the game folder, frame rate, resolution and stream budget live in options.ini there; " +
                "click the game status badge to pick the game folder again.",
                "KittyGasm-More Orgasmic — Could Not Start",
                MessageBoxButton.OK,
                MessageBoxImage.Error);
        }
        else if (crashCode is int failedCode)
        {
            var ask = MessageBox.Show(
                $"GTA VI exited unexpectedly with code {BugReporter.FormatExitCode(failedCode)}.\n\n" +
                "Would you like to package redacted logs (larp zip-logs) and open a pre-filled GitHub bug report draft in your browser?\n\n" +
                "Nothing is uploaded automatically — you review everything before submitting.",
                "KittyGasm-More Orgasmic — Crash Helper",
                MessageBoxButton.YesNo,
                MessageBoxImage.Warning);
            if (ask == MessageBoxResult.Yes)
            {
                await RunGuidedBugReportAsync(failedCode);
            }
        }
    }

    private void ApplyHardwareLabels(HardwareProfile hw)
    {
        var hasDlss = HardwareAdvisor.HasDlssDll(CnfRoot);
        var family = hw.UpscalerFamilyLabel(hasDlss);
        var prefix = (hw.Vendor == GpuVendor.Nvidia && hasDlss) ? "dlss" : "fsr";
        var nativeSuffix = (hw.Vendor == GpuVendor.Amd && hw.SupportsFsr4) ? "(100% + ML)" : "(100%)";

        var labels = new Dictionary<string, (string Tag, string Label)>
        {
            ["native"] = ($"{prefix}:native", $"{family} Native AA {nativeSuffix}"),
            ["ultra quality"] = ($"{prefix}:ultra quality", $"{family} Ultra Quality (77%)"),
            ["quality"] = ($"{prefix}:quality", $"{family} Quality (67%)"),
            ["balanced"] = ($"{prefix}:balanced", $"{family} Balanced (58%)"),
            ["performance"] = ($"{prefix}:performance", $"{family} Performance (50%)")
        };

        var showFastFsr3 = hw.Vendor == GpuVendor.Amd && hw.SupportsFsr4;
        var showOptInFsr4 = hw.Vendor == GpuVendor.Amd && !hw.SupportsFsr4 && hw.AmdGeneration == AmdArch.Rdna2;
        foreach (var item in UpscalerBox.Items.OfType<ComboBoxItem>())
        {
            var tag = item.Tag?.ToString() ?? "";
            var colon = tag.IndexOf(':');
            if (colon <= 0) continue;
            var engine = tag[..colon];
            if (engine == "fsr3")
            {
                item.Visibility = showFastFsr3 ? Visibility.Visible : Visibility.Collapsed;
                continue;
            }
            if (engine == "fsr4")
            {
                item.Visibility = showOptInFsr4 ? Visibility.Visible : Visibility.Collapsed;
                continue;
            }
            if (engine is not ("fsr" or "dlss")) continue;
            var mode = tag[(colon + 1)..];
            if (labels.TryGetValue(mode, out var info))
            {
                item.Tag = info.Tag;
                item.Content = info.Label;
            }
        }

        AutoConfigButton.ToolTip = "Click to auto-configure for your PC:\n\n" + hw.SummaryBlock();
    }

    private void AutoConfigButton_Click(object sender, RoutedEventArgs e)
    {
        if (_running || _updating) return;
        _hardware = HardwareAdvisor.Detect();
        ApplyHardwareLabels(_hardware);
        UpdateAsyncComputeState();
        PromptAutoConfigure(isFirstRun: false);
    }

    private void PromptAutoConfigure(bool isFirstRun)
    {
        var hw = _hardware ?? HardwareAdvisor.Detect();
        var preset = HardwareAdvisor.Recommend(hw, HardwareAdvisor.HasDlssDll(CnfRoot));

        var intro = isFirstRun
            ? "First-time setup detected! KittyGasm-More Orgasmic scanned your PC hardware and monitor:"
            : "Detected PC hardware and monitor:";
        var unsupportedGpu = HardwareAdvisor.UnsupportedGpuReason(hw.Vendor, hw.GpuName);
        if (unsupportedGpu != null)
            intro = $"⚠ {hw.GpuName} is not supported by KittyGasm-More Orgasmic (it needs a DirectX 12 Ultimate GPU) — see the first note below.\n\n" + intro;

        var msg =
            $"{intro}\n\n" +
            hw.SummaryBlock() + "\n\n" +
            "Recommended Settings:\n" +
            preset.SummaryBlock() + "\n\n" +
            "Apply and save these settings now?";

        var answer = MessageBox.Show(
            msg,
            "KittyGasm-More Orgasmic — Hardware Auto-Configure",
            MessageBoxButton.YesNo,
            unsupportedGpu != null ? MessageBoxImage.Warning : MessageBoxImage.Information);

        if (answer != MessageBoxResult.Yes) return;

        _loading = true;
        try
        {
            SelectTag(ConsoleBox, preset.ProfileId, "series-x");
            SelectTag(RtLevelBox, "default", "default");
            SelectTag(DisplayModeBox, preset.DisplayMode, "borderless");
            SelectTag(ResolutionBox, preset.Resolution, "2560x1440");
            SelectTag(FrameRateBox, preset.FrameRate, "60");
            SelectTag(UpscalerBox, preset.UpscalerTag, "fsr:quality");
            SelectTag(FrameGenBox, preset.FrameGenTag, "off");
            SelectTag(StreamingBox, preset.StreamingPreset, "auto");
            SelectPipelineThreadsTag(preset.PipelineThreads);
            SelectCorePlacementTag(preset.CorePlacementTag);
            SelectTag(AntiLagBox, preset.AntiLagTag, "0");
            SkipIntroCheck.IsChecked = preset.SkipIntro;
            _resetSyncIntervalOnNextSave = true;
            UpdateFrameGenEnabled();
        }
        finally
        {
            _loading = false;
        }

        try
        {
            SaveToDisk();
            // The preset the device table chose also sets its sharpening and its game settings (as picking it does).
            if (LauncherProfiles.ById(preset.ProfileId) is { } chosen) WriteProfileSettings(chosen);
            var eightGb = ApplyEightGbBudgets(hw);
            StatusText.Foreground = (Brush)FindResource("AccentGreen");
            StatusText.Text = $"Auto-configured for {hw.ShortGpuLabel()}: {preset.ProfileLabel} ({preset.Resolution}, {preset.UpscalerFriendly}, {preset.FrameRate} FPS)."
                + (eightGb ? " 8 GB card: stream budget 2000 MB, texture detail 1 level down." : "");
        }
        catch (Exception ex)
        {
            MessageBox.Show("Could not save auto-configured settings: " + ex.Message, "KittyGasm-More Orgasmic", MessageBoxButton.OK, MessageBoxImage.Error);
        }
    }

    private static string ProfileFile => Path.Combine(CnfRoot, "launcher-profile.txt");

    /// <summary>The profile saved last (launcher-profile.txt); the console selector is set from it and the menu's console target.</summary>
    private string _savedProfile = "custom";

    /// <summary>The saved profile, read back at the start.</summary>
    private void LoadProfileState()
    {
        var profile = "custom";
        var rtLevel = "default";
        try
        {
            if (File.Exists(ProfileFile))
                foreach (var line in File.ReadAllLines(ProfileFile))
                {
                    var eq = line.IndexOf('=');
                    if (eq <= 0) continue;
                    var key = line[..eq].Trim();
                    var value = line[(eq + 1)..].Trim();
                    if (key == "profile") profile = value;
                    else if (key == "rt_level") rtLevel = value;
                }
        }
        catch { }
        _savedProfile = profile;
        SelectTag(RtLevelBox, rtLevel, "default");
    }

    /// <summary>
    /// The one console selector: a profile of the five when the menu's console target is still the one it sets
    /// (the F10 menu can change the target), else Custom for the target.
    /// </summary>
    private void SelectConsoleBox(string menuConsole)
    {
        var target = menuConsole == "series-s" ? "series-s" : "series-x";
        var tag = LauncherProfiles.ById(_savedProfile) is { } p && p.Console == target
            ? p.Id
            : target == "series-s" ? "custom-s" : "custom-x";
        SelectTag(ConsoleBox, tag, "custom-x");
    }

    /// <summary>The console target of the selection: "series-x" or "series-s".</summary>
    private string SelectedConsole()
    {
        var tag = SelectedTag(ConsoleBox);
        return LauncherProfiles.ById(tag)?.Console ?? (tag == "custom-s" ? "series-s" : "series-x");
    }

    /// <summary>The ray tracing level picked: "default", "low", "medium" or "high".</summary>
    private string SelectedRtLevel() => RtLevelBox == null ? "default" : SelectedTag(RtLevelBox);

    /// <summary>The selected profile's id, or "custom".</summary>
    private string SelectedProfileId() => LauncherProfiles.ById(SelectedTag(ConsoleBox))?.Id ?? "custom";

    private static string ProfileBaselineFile => Path.Combine(Path.GetDirectoryName(SettingsIni)!, "profile-baseline.ini");

    private void SaveProfileState()
    {
        if (ConsoleBox == null) return;
        try
        {
            var profile = SelectedProfileId();
            _savedProfile = profile;
            // The Auto scan's async verdict is kept too, for later use: whether this PC can run async
            // compute and, when it cannot, why (the slider locks on it).
            var locked = AsyncComputeLockedReason();
            File.WriteAllText(ProfileFile,
                $"profile={profile}\nrt_level={SelectedRtLevel()}\n"
                + $"async_supported={(locked == null ? "yes" : "no")}\nasync_reason={(locked ?? "").Replace('\r', ' ').Replace('\n', ' ')}\n"
                + $"gpu={_hardware?.GpuName ?? ""}\n",
                new UTF8Encoding(false));
            WriteProfileBaseline(LauncherProfiles.ById(profile), SelectedRtLevel());
        }
        catch { }
    }

    /// <summary>
    /// What the game puts back when the untested page is locked again (F10): the active profile's values of it,
    /// in profile-baseline.ini beside settings.ini; empty with no profile (Custom), so it falls back to the title's own.
    /// </summary>
    private static void WriteProfileBaseline(LauncherProfile? p, string rtLevel)
    {
        var sb = new StringBuilder();
        sb.Append("; The active launcher profile's values of the game's untested settings, with the ray tracing level\n");
        sb.Append("; over it: written by the launcher, put back when F10's \"Unlock untested settings\" is switched off.\n");
        sb.Append("; Empty: no profile and no level.\n");
        var values = new Dictionary<string, string>();
        if (p != null) foreach (var kv in p.Untested) values[kv.Key] = kv.Value;
        foreach (var kv in RtLevels.Values(rtLevel)) values[kv.Key] = kv.Value;
        if (values.Count > 0)
        {
            sb.Append("[untested]\n");
            foreach (var kv in values) sb.Append(kv.Key).Append(" = ").Append(kv.Value).Append('\n');
        }
        Directory.CreateDirectory(Path.GetDirectoryName(ProfileBaselineFile)!);
        File.WriteAllText(ProfileBaselineFile, sb.ToString(), new UTF8Encoding(false));
    }

    private void RtLevelBox_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_loading || !IsLoaded || _running || _updating) return;
        ApplyRtLevel(SelectedRtLevel());
    }

    /// <summary>
    /// A ray tracing level: its values of the twelve ray-tracing rows into settings.ini; Default puts each back to
    /// what the active profile holds, or to the title's own value. The profile baseline (F10's re-lock) follows.
    /// </summary>
    private void ApplyRtLevel(string level)
    {
        try
        {
            var profile = LauncherProfiles.ById(SelectedProfileId());
            var values = RtLevels.Values(level);
            var ini = File.Exists(SettingsIni) ? File.ReadAllText(SettingsIni) : "";
            foreach (var key in RtLevels.Keys)
            {
                var value = values.TryGetValue(key, out var v) ? v
                    : profile != null && profile.Untested.TryGetValue(key, out var pv) ? pv : "default";
                ini = SetIniValue(ini, "untested", key, value);
            }
            Directory.CreateDirectory(TitleDataDir);
            File.WriteAllText(SettingsIni, ini, new UTF8Encoding(false));
            SaveProfileState();
            StatusText.Foreground = (Brush)FindResource("AccentGreen");
            StatusText.Text = level == "default"
                ? "Ray tracing level: Default (the profile's own values)."
                : $"Ray tracing level: {char.ToUpperInvariant(level[0])}{level[1..]} (the game's twelve ray-tracing rows).";
        }
        catch (Exception ex)
        {
            MessageBox.Show("Could not set the ray tracing level: " + ex.Message, "KittyGasm-More Orgasmic", MessageBoxButton.OK, MessageBoxImage.Error);
        }
    }

    private void ConsoleBox_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_loading || !IsLoaded || _running || _updating) return;
        var profile = LauncherProfiles.ById(SelectedTag(ConsoleBox));
        if (profile == null)
        {
            // Custom: only the console target is picked; everything else stays as it is.
            TryAutoSave();
            return;
        }
        ApplyProfile(profile);
    }

    /// <summary>
    /// A launcher profile: its resolution, frame rate, upscaler tier and frame generation on the launcher's
    /// controls (the upscaler's family and the frame generator follow the GPU, as the Auto button chooses
    /// them), then its sharpening and its settings of the game's locked untested page in settings.ini.
    /// </summary>
    private void ApplyProfile(LauncherProfile p)
    {
        var hw = _hardware ?? HardwareAdvisor.Detect();
        var rec = HardwareAdvisor.Recommend(hw, HardwareAdvisor.HasDlssDll(CnfRoot));
        var family = rec.Family;
        var resolution = p.Resolution == "monitor" ? rec.MonitorResolution : p.Resolution;
        var frameGen = p.FrameGen ? (family == "dlss" ? "dlss2x" : "fsr2x") : "off";
        _loading = true;
        try
        {
            SelectTag(ConsoleBox, p.Id, "custom-x");
            SelectTag(RtLevelBox, "default", "default");
            SelectTag(ResolutionBox, resolution, "2560x1440");
            SelectTag(FrameRateBox, p.FrameRate, "60");
            SelectTag(UpscalerBox, $"{family}:{p.UpscalerMode}", $"{family}:quality");
            SelectTag(FrameGenBox, frameGen, "off");
            _resetSyncIntervalOnNextSave = true;
            UpdateFrameGenEnabled();
        }
        finally
        {
            _loading = false;
        }
        try
        {
            SaveToDisk();
            WriteProfileSettings(p);
            var notes = new List<string>();
            if (ApplyEightGbBudgets(hw)) notes.Add("8 GB card: stream budget 2000 MB, texture detail 1 level down");
            StatusText.Foreground = (Brush)FindResource("AccentGreen");
            StatusText.Text = $"Profile {p.Label}: {resolution}, {p.FrameRate} FPS, {family.ToUpperInvariant()} {p.UpscalerMode}"
                + (p.FrameGen ? ", frame generation 2x" : "") + $", {p.Untested.Count} game settings"
                + (notes.Count > 0 ? "; " + string.Join("; ", notes) : "") + ".";
        }
        catch (Exception ex)
        {
            MessageBox.Show("Could not apply the profile: " + ex.Message, "KittyGasm-More Orgasmic", MessageBoxButton.OK, MessageBoxImage.Error);
        }
    }

    /// <summary>
    /// The profile's sharpening and its values of the game's locked untested page in settings.ini (the keys it
    /// leaves out go back to the title's value).
    /// </summary>
    private static void WriteProfileSettings(LauncherProfile p)
    {
        var ini = File.Exists(SettingsIni) ? File.ReadAllText(SettingsIni) : "";
        ini = SetIniValue(ini, "picture", "upscaler_sharpening", p.Sharpening);
        foreach (var key in LauncherProfiles.AllUntestedKeys())
            ini = SetIniValue(ini, "untested", key, p.Untested.TryGetValue(key, out var value) ? value : "default");
        File.WriteAllText(SettingsIni, ini, new UTF8Encoding(false));
    }

    /// <summary>
    /// On a card of 8 GB or less (8,500 MiB): the streaming budget 2,000 MB in options.ini and texture
    /// detail one level down in settings.ini, so the streamed textures stay inside the card. False on any other card.
    /// </summary>
    private bool ApplyEightGbBudgets(HardwareProfile hw)
    {
        if (!MemoryTuning.IsEightGbCard(hw)) return false;
        var ini = File.Exists(SettingsIni) ? File.ReadAllText(SettingsIni) : "";
        ini = SetIniValue(ini, "picture", "texture_detail", MemoryTuning.EightGbTextureDetail);
        File.WriteAllText(SettingsIni, ini, new UTF8Encoding(false));
        SetOptionsValue("stream_budget", MemoryTuning.EightGbStreamBudget);
        return true;
    }

    /// <summary>A line of options.ini (`key = value`) set, the file's other lines and comments kept.</summary>
    private static void SetOptionsValue(string key, string value)
    {
        var text = File.Exists(OptionsIni) ? File.ReadAllText(OptionsIni) : "";
        var line = $"{key} = {value}";
        var pattern = $@"^[ \t]*{Regex.Escape(key)}[ \t]*=.*$";
        text = Regex.IsMatch(text, pattern, RegexOptions.Multiline)
            ? Regex.Replace(text, pattern, line, RegexOptions.Multiline)
            : text + (text.Length > 0 && !text.EndsWith('\n') ? "\n" : "") + line + "\n";
        File.WriteAllText(OptionsIni, text, new UTF8Encoding(false));
    }

    private void RunHardwareSelfTest(string outPath)
    {
        var sb = new StringBuilder();
        var hw = _hardware ?? HardwareAdvisor.Detect();
        var livePreset = HardwareAdvisor.Recommend(hw, HardwareAdvisor.HasDlssDll(CnfRoot));
        sb.AppendLine("=== LIVE MACHINE ===");
        sb.AppendLine(hw.SummaryBlock());
        sb.AppendLine($"Tier={hw.Tier} SupportsFsr4={hw.SupportsFsr4} Hybrid={hw.HasHybridGraphics}");
        sb.AppendLine("--- Live Preset ---");
        sb.AppendLine(livePreset.SummaryBlock());

        // Synthetic matrix verification across AMD Ryzen (single-CCD, X3D, dual-CCD), Intel (non-hybrid, 12th-14th Gen, Core Ultra),
        // and Radeon RX 6000 (RDNA 2), RX 7000 (RDNA 3), RX 9000 (RDNA 4), NVIDIA RTX, and Intel Arc
        var cases = new (string Label, HardwareProfile Profile, bool HasDlss)[]
        {
            FullProfile("RX 9070 XT (16GB) + Core Ultra 7 270K Plus (8P+16E) @ 1440p 165Hz", "Intel(R) Core(TM) Ultra 7 270K Plus", 24, 24, 8, 16, 1, false, 32, "AMD Radeon RX 9070 XT", GpuVendor.Amd, 16, 2560, 1440, 165),
            FullProfile("RX 9070 XT (16GB) + Ryzen 7 9800X3D @ 4K 144Hz", "AMD Ryzen 7 9800X3D 8-Core Processor", 8, 16, 0, 0, 1, false, 32, "AMD Radeon RX 9070 XT", GpuVendor.Amd, 16, 3840, 2160, 144),
            FullProfile("RX 9060 XT (16GB) + Ryzen 5 7600X @ 1440p 144Hz", "AMD Ryzen 5 7600X 6-Core Processor", 6, 12, 0, 0, 1, false, 32, "AMD Radeon RX 9060 XT", GpuVendor.Amd, 16, 2560, 1440, 144),
            FullProfile("RX 9060 (8GB) + Ryzen 5 5600X @ 1080p 144Hz", "AMD Ryzen 5 5600X 6-Core Processor", 6, 12, 0, 0, 1, false, 16, "AMD Radeon RX 9060", GpuVendor.Amd, 8, 1920, 1080, 144),
            FullProfile("RX 7900 XTX (24GB) + Ryzen 7 5800X3D @ 1440p 165Hz", "AMD Ryzen 7 5800X3D 8-Core Processor", 8, 16, 0, 0, 1, false, 32, "AMD Radeon RX 7900 XTX", GpuVendor.Amd, 24, 2560, 1440, 165),
            FullProfile("RX 7900 XTX (24GB) + Ryzen 9 7950X3D (Dual-CCD X3D) @ 4K 120Hz", "AMD Ryzen 9 7950X3D 16-Core Processor", 16, 32, 0, 0, 2, true, 64, "AMD Radeon RX 7900 XTX", GpuVendor.Amd, 24, 3840, 2160, 120),
            FullProfile("RX 7900 XT (20GB) + i7-13700K (8P+8E) @ 4K 120Hz", "13th Gen Intel(R) Core(TM) i7-13700K", 16, 24, 8, 8, 1, false, 32, "AMD Radeon RX 7900 XT", GpuVendor.Amd, 20, 3840, 2160, 120),
            FullProfile("RX 7800 XT (16GB) + Ryzen 7 7800X3D @ 1440p 165Hz", "AMD Ryzen 7 7800X3D 8-Core Processor", 8, 16, 0, 0, 1, false, 32, "AMD Radeon RX 7800 XT", GpuVendor.Amd, 16, 2560, 1440, 165),
            FullProfile("RX 7700 XT (12GB) + Ryzen 5 7600 @ 1440p 144Hz", "AMD Ryzen 5 7600 6-Core Processor", 6, 12, 0, 0, 1, false, 32, "AMD Radeon RX 7700 XT", GpuVendor.Amd, 12, 2560, 1440, 144),
            FullProfile("RX 7600 XT (16GB Navi 33) + Ryzen 5 5600 @ 1440p 144Hz", "AMD Ryzen 5 5600 6-Core Processor", 6, 12, 0, 0, 1, false, 16, "AMD Radeon RX 7600 XT", GpuVendor.Amd, 16, 2560, 1440, 144),
            FullProfile("RX 6900 XT (16GB) + i5-13600K (6P+8E) @ 1440p 144Hz", "13th Gen Intel(R) Core(TM) i5-13600K", 14, 20, 6, 8, 1, false, 32, "AMD Radeon RX 6900 XT", GpuVendor.Amd, 16, 2560, 1440, 144),
            FullProfile("RX 6800 XT (16GB) + Ryzen 9 5900X (Dual-CCD) @ 1440p 144Hz", "AMD Ryzen 9 5900X 12-Core Processor", 12, 24, 0, 0, 2, false, 32, "AMD Radeon RX 6800 XT", GpuVendor.Amd, 16, 2560, 1440, 144),
            FullProfile("RX 6700 XT (12GB) + i5-13400F (6P+4E) @ 1080p 144Hz", "13th Gen Intel(R) Core(TM) i5-13400F", 10, 16, 6, 4, 1, false, 32, "AMD Radeon RX 6700 XT", GpuVendor.Amd, 12, 1920, 1080, 144),
            FullProfile("RX 6600 (8GB) + Ryzen 5 5500 @ 1080p 60Hz", "AMD Ryzen 5 5500", 6, 12, 0, 0, 1, false, 16, "AMD Radeon RX 6600", GpuVendor.Amd, 8, 1920, 1080, 60),
            FullProfile("RTX 4060 (8GB) + i5-12400F @ 4K 60Hz", "12th Gen Intel(R) Core(TM) i5-12400F", 6, 12, 0, 0, 1, false, 16, "NVIDIA GeForce RTX 4060", GpuVendor.Nvidia, 8, 3840, 2160, 60),
            FullProfile("RTX 2080 Ti (11GB) + i7-9700K (8C/8T) @ 1440p", "Intel(R) Core(TM) i7-9700K", 8, 8, 0, 0, 1, false, 32, "NVIDIA GeForce RTX 2080 Ti", GpuVendor.Nvidia, 11, 2560, 1440, 144),
            FullProfile("Arc B580 (12GB) + i5-13400F (6P+4E) @ 1440p", "13th Gen Intel(R) Core(TM) i5-13400F", 10, 16, 6, 4, 1, false, 32, "Intel(R) Arc(TM) B580 Graphics", GpuVendor.Intel, 12, 2560, 1440, 144),
            FullProfile("RX 5700 XT (8GB RDNA1) + Ryzen 5 3600 @ 1440p (unsupported)", "AMD Ryzen 5 3600 6-Core Processor", 6, 12, 0, 0, 2, false, 16, "AMD Radeon RX 5700 XT", GpuVendor.Amd, 8, 2560, 1440, 144),
        };

        static (string, HardwareProfile, bool) FullProfile(
            string label, string cpu, int cores, int threads, int pCores, int eCores, int l3Domains, bool asymL3,
            int ramGiB, string gpu, GpuVendor vendor, double vramGiB, int w, int h, int hz)
        {
            var amdGen = HardwareAdvisor.ClassifyAmdArch(vendor, gpu);
            return (label, new HardwareProfile
            {
                CpuName = cpu, PhysicalCores = cores, LogicalCores = threads, PCores = pCores, ECores = eCores,
                L3DomainCount = l3Domains, HasAsymmetricL3 = asymL3, RamGiB = ramGiB,
                GpuName = gpu, Vendor = vendor, AmdGeneration = amdGen, VramGiB = vramGiB,
                SupportsFsr4 = HardwareAdvisor.AmdRunsFsr4(vendor, gpu, amdGen),
                Tier = HardwareAdvisor.ClassifyGpuTier(vendor, gpu, vramGiB, amdGen),
                DisplayWidth = w, DisplayHeight = h, DisplayRefreshHz = hz, DisplayScalePercent = 100
            }, false);
        }

        foreach (var (label, prof, dlss) in cases)
        {
            var p = HardwareAdvisor.Recommend(prof, dlss);
            sb.AppendLine();
            sb.AppendLine($"=== {label} ===");
            sb.AppendLine($"arch={prof.AmdGeneration} tier={prof.Tier} cpu={prof.CoreTopologySummary()}");
            sb.AppendLine($"console={p.ConsoleProfile} res={p.Resolution} disp={p.DisplayMode} up={p.UpscalerTag} ({p.UpscalerFriendly}) fps={p.FrameRate} pipe={p.PipelineThreads} cores={p.CorePlacementTag} stream={p.StreamingPreset}");
            foreach (var n in p.Notes) sb.AppendLine("  note: " + n);
        }

        Directory.CreateDirectory(Path.GetDirectoryName(outPath)!);
        File.WriteAllText(outPath, sb.ToString());
    }

    private async void BugButton_Click(object sender, RoutedEventArgs e)
    {
        if (_running || _updating) return;

        var confirm = MessageBox.Show(
            "Prepare a GitHub bug report?\n\n" +
            "This will:\n" +
            "1. Run 'larp.exe zip-logs' to create a path-redacted log archive.\n" +
            "2. Open File Explorer with that .zip highlighted so you can inspect it.\n" +
            "3. Open a pre-filled GitHub issue draft in your browser.\n\n" +
            "Nothing is sent automatically — you review and submit it yourself.",
            "KittyGasm-More Orgasmic — Report Bug",
            MessageBoxButton.YesNo,
            MessageBoxImage.Information);
        if (confirm != MessageBoxResult.Yes) return;

        await RunGuidedBugReportAsync(_lastCrashExitCode);
    }

    private async Task RunGuidedBugReportAsync(int? exitCode)
    {
        BugButton.IsEnabled = false;
        var prevText = StatusText.Text;
        try
        {
            StatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
            StatusText.Text = "Packaging redacted logs with larp.exe zip-logs…";

            var ctx = new BugReportContext(
                CnfRoot: CnfRoot,
                BuildVersion: Updater.FormatVersion(Updater.GetInstalledVersion(BuildTxt)),
                ConsoleProfile: $"{SelectedProfileId()} ({SelectedConsole()})",
                Resolution: SelectedTag(ResolutionBox),
                Upscaler: SelectedTag(UpscalerBox),
                FrameGen: SelectedTag(FrameGenBox),
                ExitCode: exitCode);

            var result = await BugReporter.PrepareReportAsync(ctx);
            BugReporter.OpenReportInBrowserAndExplorer(result);

            StatusText.Foreground = (Brush)FindResource("AccentGreen");
            StatusText.Text = result.ZipPath != null
                ? $"✓ Draft opened in browser — drag {Path.GetFileName(result.ZipPath)} into the issue."
                : "✓ Bug report draft opened in browser.";
        }
        catch (Exception ex)
        {
            StatusText.Foreground = (Brush)FindResource("TextMuted");
            StatusText.Text = prevText;
            MessageBox.Show("Could not prepare bug report: " + ex.Message, "KittyGasm-More Orgasmic", MessageBoxButton.OK, MessageBoxImage.Error);
        }
        finally
        {
            BugButton.IsEnabled = !_running;
        }
    }

    private bool _clearingCache;

    /// <summary>
    /// Troubleshooting: removes the whole translated-shader cache after saying its size and what clearing costs.
    /// Refused while the game runs. Old builds' translations need no button: larp removes them itself.
    /// </summary>
    private async void ClearCacheButton_Click(object sender, RoutedEventArgs e)
    {
        if (_clearingCache || _updating) return;
        if (_running || ShaderCache.GameRunning())
        {
            MessageBox.Show("Close the game first: the shader cache is in use while it runs.",
                "KittyGasm-More Orgasmic — Shader cache", MessageBoxButton.OK, MessageBoxImage.Information);
            return;
        }
        var dir = ShaderCache.Dir(CnfRoot);
        _clearingCache = true;
        ClearCacheButton.IsEnabled = false;
        StatusText.Foreground = (Brush)FindResource("TextMuted");
        StatusText.Text = "Measuring the shader cache…";
        try
        {
            var (files, bytes) = await Task.Run(() => ShaderCache.Measure(dir));
            if (files == 0)
            {
                StatusText.Text = "The shader cache is empty.";
                return;
            }
            var answer = MessageBox.Show(
                $"The shader cache holds {files:N0} files ({ShaderCache.Size(bytes)}).\n\n" +
                "Clearing it is for troubleshooting, e.g. graphics glitches or crashes that started after a driver update. " +
                "Translations from older versions are already removed automatically a few minutes into each session.\n\n" +
                "The next start translates every shader again: about 8 minutes at the menu, using every CPU core.\n\n" +
                "Clear the shader cache now?",
                "KittyGasm-More Orgasmic — Shader cache", MessageBoxButton.YesNo, MessageBoxImage.Warning, MessageBoxResult.No);
            if (answer != MessageBoxResult.Yes)
            {
                StatusText.Text = $"Shader cache kept ({files:N0} files, {ShaderCache.Size(bytes)}).";
                return;
            }
            PlayButton.IsEnabled = false;
            var progress = new Progress<long>(n => StatusText.Text = $"Clearing the shader cache… {n:N0} of {files:N0} files");
            var (removed, freed) = await Task.Run(() => ShaderCache.Clear(dir, progress));
            StatusText.Foreground = (Brush)FindResource("AccentGreen");
            StatusText.Text = removed >= files
                ? $"✓ Shader cache cleared ({ShaderCache.Size(freed)} freed). The next start rebuilds shaders (about 8 minutes)."
                : $"✓ Shader cache cleared: {removed:N0} of {files:N0} files ({ShaderCache.Size(freed)}); the rest were in use.";
        }
        catch (Exception ex)
        {
            StatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FB7185"));
            StatusText.Text = "✕ Could not clear the shader cache: " + ex.Message.Split('\n')[0];
        }
        finally
        {
            _clearingCache = false;
            ClearCacheButton.IsEnabled = true;
            if (!_running) RefreshGameStatus();
        }
    }

    private void OpenLog_Click(object sender, RoutedEventArgs e)
    {
        var target = File.Exists(PlayLog) ? PlayLog : Path.Combine(CnfRoot, "logs");
        if (File.Exists(target) || Directory.Exists(target))
            Process.Start(new ProcessStartInfo(target) { UseShellExecute = true });
    }

    private void OpenSettings_Click(object sender, RoutedEventArgs e)
    {
        if (!File.Exists(SettingsIni))
        {
            try { SaveToDisk(); } catch { }
        }
        if (File.Exists(SettingsIni))
            Process.Start(new ProcessStartInfo(SettingsIni) { UseShellExecute = true });
    }

    private void RefreshSavesControls()
    {
        if (SavesBar == null || SavesPathText == null || SavesFolderButton == null) return;
        if (string.IsNullOrWhiteSpace(_customSavesDir))
        {
            SavesBar.Visibility = Visibility.Collapsed;
            SavesPathText.Text = "Saves: Default";
            SavesFolderButton.ToolTip = "Change Saves Folder (LARP_SAVES_DIR) — share saves across multiple recompilations. Click to browse; right-click to reset to default.";
        }
        else
        {
            SavesBar.Visibility = Visibility.Visible;
            SavesPathText.Text = "Saves: " + _customSavesDir;
            SavesPathText.ToolTip = _customSavesDir;
            SavesFolderButton.ToolTip = "Custom Saves Folder: " + _customSavesDir + "\nClick to change; right-click to reset to default.";
        }
    }

    private void SavesFolderButton_Click(object sender, RoutedEventArgs e)
    {
        var defaultSaves = Path.Combine(CnfRoot, "data", "7952987A", "saves");
        var initial = !string.IsNullOrWhiteSpace(_customSavesDir) && Directory.Exists(_customSavesDir)
            ? _customSavesDir
            : (Directory.Exists(defaultSaves) ? defaultSaves : CnfRoot);

        var dlg = new Microsoft.Win32.OpenFolderDialog
        {
            Title = "Choose Saves Folder (share saves across recompilations)",
            InitialDirectory = initial,
        };
        if (dlg.ShowDialog(this) != true || string.IsNullOrWhiteSpace(dlg.FolderName))
            return;

        var chosen = dlg.FolderName.Trim();
        var nestedSaves = Path.Combine(chosen, "saves");
        if (Directory.Exists(nestedSaves) && !Directory.Exists(Path.Combine(chosen, "0009000000000001")))
            chosen = nestedSaves;

        _customSavesDir = chosen;
        RefreshSavesControls();
        SaveToDisk();
        StatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#38BDF8"));
        StatusText.Text = "Saves folder set to: " + _customSavesDir;
    }

    private void SavesFolderButton_RightClick(object sender, MouseButtonEventArgs e)
    {
        if (string.IsNullOrWhiteSpace(_customSavesDir)) return;
        _customSavesDir = "";
        RefreshSavesControls();
        SaveToDisk();
        StatusText.Foreground = (Brush)FindResource("TextMuted");
        StatusText.Text = "Saves folder reset to default (data\\7952987A\\saves).";
    }

    private void SavesResetButton_Click(object sender, RoutedEventArgs e)
    {
        _customSavesDir = "";
        RefreshSavesControls();
        SaveToDisk();
        StatusText.Foreground = (Brush)FindResource("TextMuted");
        StatusText.Text = "Saves folder reset to default (data\\7952987A\\saves).";
    }

    private void UpdateBadge_Click(object sender, MouseButtonEventArgs e) => UpdateButton_Click(sender, new RoutedEventArgs());

    private void UpdateButton_RightClick(object sender, MouseButtonEventArgs e)
    {
        e.Handled = true;
        OpenVersionSwitcher();
    }

    private void VersionsButton_Click(object sender, RoutedEventArgs e) => OpenVersionSwitcher();

    private void OpenVersionSwitcher()
    {
        if (_updating || _running) return;
        var dlg = new VersionsWindow(CnfRoot, BuildTxt) { Owner = this };
        dlg.ShowDialog();
        if (dlg.AppliedVersionSwitch)
        {
            Close();
        }
    }

    private async void UpdateButton_Click(object sender, RoutedEventArgs e)
    {
        if (_updating || _running) return;

        if (_availableUpdate != null)
        {
            await PromptAndInstallUpdateAsync(_availableUpdate);
            return;
        }

        var result = await CheckForUpdatesAsync(silent: false);
        if (result?.UpdateAvailable == true && result.Latest != null)
        {
            await PromptAndInstallUpdateAsync(result.Latest);
        }
    }

    private async Task<UpdateCheckResult?> CheckForUpdatesAsync(bool silent)
    {
        if (_updating) return null;
        _updating = true;
        try
        {
            UpdateButton.IsEnabled = false;
            VersionsButton.IsEnabled = false;
            if (!silent)
            {
                UpdateButton.Content = "…";
                StatusText.Foreground = (Brush)FindResource("TextMuted");
                StatusText.Text = "Checking GitHub for the latest KittyGasm-More Orgasmic release…";
            }

            var result = await Updater.CheckLatestReleaseAsync(BuildTxt);
            if (result.Error != null)
            {
                _availableUpdate = null;
                UpdateBadge.Visibility = Visibility.Collapsed;
                UpdateButton.Style = (Style)FindResource("SecondaryButton");
                UpdateButton.Content = "↻";
                UpdateButton.ToolTip = $"Last check failed ({result.Error}). Click to retry.";
                if (!silent)
                {
                    StatusText.Foreground = (Brush)FindResource("TextMuted");
                    StatusText.Text = "Could not check GitHub for updates: " + result.Error;
                }
                return result;
            }

            if (result.UpdateAvailable && result.Latest != null)
            {
                _availableUpdate = result.Latest;
                var latestVer = Updater.FormatVersion(result.Latest.ParsedVersion);
                var currentVer = Updater.FormatVersion(result.CurrentVersion);
                UpdateBadgeText.Text = $"★ {latestVer}";
                UpdateBadge.Visibility = Visibility.Visible;
                UpdateButton.Style = (Style)FindResource("UpdateAlertButton");
                UpdateButton.Content = $"⬇ {latestVer}";
                UpdateButton.ToolTip = $"Update available: {latestVer} (installed: {currentVer}). Click to download and install.";
                StatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
                StatusText.Text = $"★ Update available: {latestVer} (installed: {currentVer}) — click ⬇ {latestVer} to update.";
            }
            else
            {
                _availableUpdate = null;
                var currentVer = Updater.FormatVersion(result.CurrentVersion);
                UpdateBadge.Visibility = Visibility.Collapsed;
                UpdateButton.Style = (Style)FindResource("SecondaryButton");
                UpdateButton.Content = "↻";
                UpdateButton.ToolTip = $"Up to date ({currentVer}). Click to check GitHub again.";
                if (!silent)
                {
                    StatusText.Foreground = (Brush)FindResource("AccentGreen");
                    StatusText.Text = $"✓ KittyGasm-More Orgasmic {currentVer} is up to date.";
                }
            }

            return result;
        }
        finally
        {
            _updating = false;
            UpdateButton.IsEnabled = !_running;
            VersionsButton.IsEnabled = !_running;
        }
    }

    private async Task PromptAndInstallUpdateAsync(ReleaseInfo release)
    {
        if (Process.GetProcessesByName("larp").Length > 0 ||
            Process.GetProcessesByName("game_scarlett_master").Length > 0)
        {
            MessageBox.Show(
                "Please close GTA VI / larp.exe before installing the update.",
                "KittyGasm-More Orgasmic Updater",
                MessageBoxButton.OK,
                MessageBoxImage.Warning);
            return;
        }

        var currentVer = Updater.FormatVersion(Updater.GetInstalledVersion(BuildTxt));
        var targetVer = Updater.FormatVersion(release.ParsedVersion);

        if (release.UpdateZip == null && release.LarpExe == null && release.LauncherExe == null)
        {
            var open = MessageBox.Show(
                $"KittyGasm-More Orgasmic {targetVer} is available on GitHub (installed: {currentVer}), but no automatic download package was attached.\n\nOpen the release page in your browser?",
                "KittyGasm-More Orgasmic Updater",
                MessageBoxButton.YesNo,
                MessageBoxImage.Information);
            if (open == MessageBoxResult.Yes)
            {
                Process.Start(new ProcessStartInfo(release.HtmlUrl) { UseShellExecute = true });
            }
            return;
        }

        var sizeNote = release.UpdateZip is { Size: > 0 } z
            ? $" ({z.Size / (1024.0 * 1024.0):0.0} MB)"
            : "";

        var confirm = MessageBox.Show(
            $"Update KittyGasm-More Orgasmic from {currentVer} to {targetVer}{sizeNote}?\n\n" +
            "Your game files, saves, settings, and shader cache will not be modified. " +
            "The launcher will download, verify, apply the update, and restart automatically.",
            "KittyGasm-More Orgasmic Updater",
            MessageBoxButton.YesNo,
            MessageBoxImage.Question);
        if (confirm != MessageBoxResult.Yes) return;

        _updating = true;
        PlayButton.IsEnabled = false;
        UpdateButton.IsEnabled = false;
        VersionsButton.IsEnabled = false;
        UpdateButton.Content = "…";

        try
        {
            var progress = new Progress<string>(msg =>
            {
                StatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
                StatusText.Text = msg;
            });

            await Updater.DownloadAndStageUpdateAsync(release, CnfRoot, progress);
            Close();
        }
        catch (Exception ex)
        {
            _updating = false;
            PlayButton.IsEnabled = !_running;
            UpdateButton.IsEnabled = true;
            VersionsButton.IsEnabled = !_running;
            UpdateButton.Content = $"⬇ {targetVer}";
            StatusText.Foreground = (Brush)FindResource("TextMuted");
            StatusText.Text = "Update failed: " + ex.Message;

            var open = MessageBox.Show(
                $"Automatic update failed:\n{ex.Message}\n\nOpen the GitHub release page to download manually?",
                "KittyGasm-More Orgasmic Updater",
                MessageBoxButton.YesNo,
                MessageBoxImage.Error);
            if (open == MessageBoxResult.Yes)
            {
                Process.Start(new ProcessStartInfo(release.HtmlUrl) { UseShellExecute = true });
            }
        }
    }

    private void Close_Click(object sender, RoutedEventArgs e) => Close();

    private void ShowFailedUpdate()
    {
        var marker = Path.Combine(CnfRoot, "logs", "update-failed.txt");
        if (!File.Exists(marker)) return;
        try
        {
            var parts = File.ReadAllText(marker).Trim().Split('|', 2);
            File.Delete(marker);
            var reason = parts.Length > 1 ? parts[1] : "unknown";
            MessageBox.Show(
                $"The update to {parts[0]} did not finish:\n{reason}\n\nClose the game if it is running and press Update again. Details are in logs\\update.log.",
                "KittyGasm-More Orgasmic Updater", MessageBoxButton.OK, MessageBoxImage.Warning);
        }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
    }

    /// <summary>
    /// The bottom ✕: closes this install's game, whichever launcher started it; never the launcher (the top ✕ does
    /// that). The game is asked to close as its window's ✕ would; one still running 20 s later is ended.
    /// </summary>
    private async void QuitButton_Click(object sender, RoutedEventArgs e)
    {
        var running = GameProcesses();
        if (running.Count == 0)
        {
            StatusText.Foreground = (Brush)FindResource("TextMuted");
            StatusText.Text = "The game isn't running.";
            return;
        }
        foreach (var p in running) p.Dispose();
        var answer = MessageBox.Show(this, "Close GTA VI? Progress since the last save is lost.",
            "KittyGasm-More Orgasmic", MessageBoxButton.OKCancel, MessageBoxImage.Question);
        if (answer != MessageBoxResult.OK) return;
        QuitButton.IsEnabled = false;
        StatusText.Foreground = (Brush)FindResource("TextMuted");
        StatusText.Text = "Closing the game…";
        var games = GameProcesses();
        foreach (var p in games)
        {
            try { p.CloseMainWindow(); } catch { }
        }
        var until = DateTime.Now.AddSeconds(20);
        while (DateTime.Now < until && games.Any(p => { try { return !p.HasExited; } catch { return false; } }))
            await Task.Delay(500);
        foreach (var p in games)
        {
            try { if (!p.HasExited) p.Kill(entireProcessTree: true); } catch { }
            p.Dispose();
        }
        // A game another launcher started: nothing here waits on it, so the button and status come back now.
        if (!_running)
        {
            QuitButton.IsEnabled = true;
            StatusText.Text = "Game closed.";
        }
    }

    /// <summary>The running larp.exe processes of this install (bin\larp.exe here, not another copy's).</summary>
    private List<Process> GameProcesses()
    {
        var ours = Path.GetFullPath(Path.Combine(CnfRoot, "bin", "larp.exe"));
        var found = new List<Process>();
        foreach (var p in Process.GetProcessesByName("larp"))
        {
            string? path = null;
            try { path = p.MainModule?.FileName; } catch { }
            if (path != null && string.Equals(Path.GetFullPath(path), ours, StringComparison.OrdinalIgnoreCase)) found.Add(p);
            else p.Dispose();
        }
        return found;
    }

    // --- Helpers ---

    private static string InferStreamingTag(string? raw)
    {
        if (string.IsNullOrWhiteSpace(raw) || raw.Equals("auto", StringComparison.OrdinalIgnoreCase))
            return "auto";
        if (!int.TryParse(raw.Trim(), out var n)) return "auto";
        if (n <= 2) return "low";
        var half = Math.Clamp(Environment.ProcessorCount / 2, 4, 12);
        var auto = Math.Clamp(Environment.ProcessorCount / 4, 2, 8);
        if (n == auto) return "auto";
        return n <= half ? "high" : "max";
    }

    private static (string workers, string priority) ResolveStreamingPreset(string tag)
    {
        var cpus = Environment.ProcessorCount;
        return tag switch
        {
            "low" => ("2", "-1"),
            "high" => (Math.Clamp(cpus / 2, 4, 12).ToString(), "-1"),
            "max" => (Math.Max(2, cpus - 2).ToString(), "0"),
            _ => ("auto", "-1"),
        };
    }

    private static string SelectedTag(ComboBox box) =>
        (box.SelectedItem as ComboBoxItem)?.Tag as string ?? "";

    private static void SelectTag(ComboBox box, string value, string fallback)
    {
        for (int i = 0; i < box.Items.Count; i++)
        {
            if (box.Items[i] is ComboBoxItem item && string.Equals(item.Tag as string, value, StringComparison.OrdinalIgnoreCase))
            {
                box.SelectedIndex = i;
                return;
            }
        }
        for (int i = 0; i < box.Items.Count; i++)
        {
            if (box.Items[i] is ComboBoxItem item && string.Equals(item.Tag as string, fallback, StringComparison.OrdinalIgnoreCase))
            {
                box.SelectedIndex = i;
                return;
            }
        }
        if (box.Items.Count > 0) box.SelectedIndex = 0;
    }

    private static string Get(Dictionary<string, string> map, string key, string fallback) =>
        map.TryGetValue(key, out var v) && !string.IsNullOrWhiteSpace(v) ? v : fallback;

    private static Dictionary<string, string> ParseIni(string path)
    {
        var map = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        if (!File.Exists(path)) return map;
        foreach (var raw in File.ReadAllLines(path))
        {
            var t = raw.Trim();
            if (t.Length == 0 || t[0] is ';' or '#' or '[') continue;
            var eq = t.IndexOf('=');
            if (eq <= 0) continue;
            var val = t[(eq + 1)..].Split(';', '#')[0].Trim();
            map[t[..eq].Trim()] = val;
        }
        return map;
    }

    private static string SetIniValue(string text, string section, string key, string value)
    {
        var nl = text.Contains("\r\n", StringComparison.Ordinal) || text.Length == 0 ? "\r\n" : "\n";
        var lines = text.Replace("\r\n", "\n").Split('\n').ToList();
        var line = $"{key} = {value}";
        int? replacedAt = null;
        for (int i = lines.Count - 1; i >= 0; i--)
        {
            var t = lines[i].Trim();
            if (t.Length == 0 || t[0] is ';' or '#' or '[') continue;
            var eq = t.IndexOf('=');
            if (eq > 0 && string.Equals(t[..eq].Trim(), key, StringComparison.OrdinalIgnoreCase))
            {
                if (replacedAt == null)
                {
                    lines[i] = line;
                    replacedAt = i;
                }
                else
                {
                    lines.RemoveAt(i);
                }
            }
        }
        if (replacedAt != null)
            return string.Join(nl, lines);
        var header = "[" + section + "]";
        var h = lines.FindIndex(l => string.Equals(l.Trim(), header, StringComparison.OrdinalIgnoreCase));
        if (h < 0)
        {
            if (lines.Count > 0 && lines[^1].Length > 0) lines.Add("");
            lines.Add(header);
            lines.Add(line);
        }
        else
        {
            var next = h + 1;
            while (next < lines.Count && !lines[next].Trim().StartsWith('[')) next++;
            var at = next;
            while (at > h + 1 && lines[at - 1].Trim().Length == 0) at--;
            lines.Insert(at, line);
        }
        return string.Join(nl, lines);
    }

    private static string RemoveIniKeys(string text, params string[] keys)
    {
        var nl = text.Contains("\r\n", StringComparison.Ordinal) || text.Length == 0 ? "\r\n" : "\n";
        var lines = text.Replace("\r\n", "\n").Split('\n').ToList();
        var keySet = new HashSet<string>(keys, StringComparer.OrdinalIgnoreCase);
        for (int i = lines.Count - 1; i >= 0; i--)
        {
            var t = lines[i].Trim();
            if (t.Length == 0 || t[0] is ';' or '#' or '[') continue;
            var eq = t.IndexOf('=');
            if (eq > 0 && keySet.Contains(t[..eq].Trim()))
                lines.RemoveAt(i);
        }
        return string.Join(nl, lines);
    }

    private static string RemoveIniSection(string text, string section)
    {
        var nl = text.Contains("\r\n", StringComparison.Ordinal) || text.Length == 0 ? "\r\n" : "\n";
        var lines = text.Replace("\r\n", "\n").Split('\n').ToList();
        var header = "[" + section + "]";
        for (int i = 0; i < lines.Count; i++)
        {
            if (string.Equals(lines[i].Trim(), header, StringComparison.OrdinalIgnoreCase))
            {
                int end = i + 1;
                while (end < lines.Count && !lines[end].Trim().StartsWith('[')) end++;
                lines.RemoveRange(i, end - i);
                while (lines.Count > 0 && string.IsNullOrWhiteSpace(lines[^1]))
                    lines.RemoveAt(lines.Count - 1);
                break;
            }
        }
        return string.Join(nl, lines);
    }

    private static string? ReadPsEnv(string text, string varName)
    {
        var m = Regex.Match(text, $@"^\s*\$env:{Regex.Escape(varName)}\s*=\s*['""]([^'""]*)['""]", RegexOptions.Multiline | RegexOptions.IgnoreCase);
        return m.Success ? m.Groups[1].Value : null;
    }

    private static string SetPsEnv(string text, string varName, string value)
    {
        var escaped = value.Replace("'", "''");
        var pattern = $@"^(\s*\$env:{Regex.Escape(varName)}\s*=\s*)['""][^'""]*['""]";
        if (Regex.IsMatch(text, pattern, RegexOptions.Multiline | RegexOptions.IgnoreCase))
        {
            return Regex.Replace(text, pattern, m => $"{m.Groups[1].Value}'{escaped}'", RegexOptions.Multiline | RegexOptions.IgnoreCase);
        }
        var nl = text.Contains("\r\n", StringComparison.Ordinal) ? "\r\n" : "\n";
        const string anchor = "$env:LARP_FSR_PATH = Join-Path $bin 'fsr'";
        if (text.Contains(anchor, StringComparison.Ordinal))
        {
            return text.Replace(anchor, anchor + nl + $"$env:{varName} = '{escaped}'");
        }
        return text + nl + $"$env:{varName} = '{escaped}'";
    }
}
