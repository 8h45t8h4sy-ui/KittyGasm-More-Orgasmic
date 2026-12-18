using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;

namespace CnfLauncher;

public partial class DlssWindow : Window
{
    private readonly string _cnfRoot;
    private bool _loading;
    private bool _busy;

    public bool NrEnabled { get; private set; }
    public string NrScale { get; private set; }
    public bool WrongGpuSr { get; private set; }
    public string RrMode { get; private set; }
    public string DlssFg { get; private set; } = "off";
    public string DlssgModel { get; private set; } = "lite";
    private readonly string? _arch;
    private readonly string? _detectedGameDir;

    private string NrDll => Path.Combine(_cnfRoot, "bin", "dlssnr", "kgnr.dll");
    private string NrData => Path.Combine(_cnfRoot, "bin", "dlssnr", "dlssnr-amd");
    private string NrExtractor => NrLibraries.ExtractorPath(_cnfRoot);

    public DlssWindow(string cnfRoot, bool nrEnabled, string nrScale, bool wrongGpuSr, string rrMode,
        string dlssFg = "off", string gpuName = "")
    {
        InitializeComponent();
        _cnfRoot = cnfRoot;
        NrEnabled = nrEnabled;
        NrScale = nrScale;
        WrongGpuSr = wrongGpuSr;
        RrMode = rrMode;
        DlssFg = dlssFg;
        DlssgModel = DlssgLibraries.ReadModel(cnfRoot);
        _arch = DlssgLibraries.ArchFor(gpuName);
        _detectedGameDir = DlssGameImporter.DetectKnownDlssGameFolder();

        _loading = true;
        try
        {
            NeuralCheck.IsChecked = nrEnabled;
            SelectTag(NrScaleBox, nrScale, "1");
            WrongGpuSrCheck.IsChecked = wrongGpuSr;
            SelectTag(RayReconBox, rrMode, "off");
            SelectTag(DlssFgBox, dlssFg, "off");
            SelectTag(DlssgModelBox, DlssgModel, "lite");
        }
        finally
        {
            _loading = false;
        }
        RefreshAll();
    }

    private static void SelectTag(ComboBox box, string tag, string fallback)
    {
        foreach (ComboBoxItem item in box.Items)
        {
            if (string.Equals(item.Tag?.ToString(), tag, StringComparison.OrdinalIgnoreCase))
            {
                box.SelectedItem = item;
                return;
            }
        }
        foreach (ComboBoxItem item in box.Items)
        {
            if (string.Equals(item.Tag?.ToString(), fallback, StringComparison.OrdinalIgnoreCase))
            {
                box.SelectedItem = item;
                return;
            }
        }
    }

    private static string SelectedTag(ComboBox box)
        => (box.SelectedItem as ComboBoxItem)?.Tag?.ToString() ?? "";

    private bool NrModelPresent()
        => File.Exists(Path.Combine(NrData, "dlssnr-small.bin")) || File.Exists(Path.Combine(NrData, "dlssnr.bin"));

    private void SetStatus(string text, string hexColor = "#94A3B8")
    {
        DialogStatusText.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString(hexColor));
        DialogStatusText.Text = text;
    }

    private void RefreshAll()
    {
        var enabled = !_busy;
        ImportGameButton.IsEnabled = enabled;
        NeuralCheck.IsEnabled = enabled;
        NrScaleBox.IsEnabled = enabled;
        NrDownloadRuntimeButton.IsEnabled = enabled;
        NrInjectRuntimeButton.IsEnabled = enabled;
        RayReconBox.IsEnabled = enabled;
        WrongGpuSrCheck.IsEnabled = enabled;
        SrGetWrongGpuButton.IsEnabled = enabled;
        SrDownloadDlssButton.IsEnabled = enabled;
        SrConvertModelMButton.IsEnabled = enabled;
        RrDownloadFsrButton.IsEnabled = enabled;
        RrGetWrongGpuButton.IsEnabled = enabled;
        RrDownloadDlssdButton.IsEnabled = enabled;
        RrConvertDlssdButton.IsEnabled = enabled;
        DlssFgBox.IsEnabled = enabled;
        DlssgModelBox.IsEnabled = enabled;
        DlssgGetHostButton.IsEnabled = enabled;
        DlssgDownloadButton.IsEnabled = enabled;
        DlssgSetupButton.IsEnabled = enabled;
        DoneButton.IsEnabled = enabled;
        RefreshDlssg();

        if (_detectedGameDir != null)
        {
            ImportGameBadge.Foreground = (Brush)FindResource("AccentGreen");
            ImportGameBadge.Text = "✓ Game detected";
        }
        else
        {
            ImportGameBadge.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#94A3B8"));
            ImportGameBadge.Text = "Independent local copy";
        }

        // DLSS5NR status
        if (NrModelPresent())
        {
            NrModelBadge.Foreground = (Brush)FindResource("AccentGreen");
            NrModelBadge.Text = File.Exists(Path.Combine(NrData, "dlssnr-small.bin"))
                ? "✓ Small model ready"
                : "✓ Model ready";
        }
        else if (File.Exists(NrLibraries.RuntimePath(_cnfRoot)))
        {
            NrModelBadge.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#93C5FD"));
            NrModelBadge.Text = "Runtime ready — inject";
        }
        else
        {
            NrModelBadge.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
            NrModelBadge.Text = "⚠ Runtime needed";
        }

        // AMD FSR-RR status
        var hasFsr = RrLibraries.HasFsrDenoiser(_cnfRoot);
        if (hasFsr)
        {
            FsrRrBadge.Foreground = (Brush)FindResource("AccentGreen");
            FsrRrBadge.Text = "✓ Installed in bin\\fsr\\ (amd_fidelityfx_denoiser_dx12.dll)";
            RrDownloadFsrButton.Content = "✓ Installed";
        }
        else
        {
            FsrRrBadge.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
            FsrRrBadge.Text = "⚠ Not installed — click Get FSR-RR (9 MB)";
            RrDownloadFsrButton.Content = "⬇ Get FSR-RR (9 MB)";
        }

        // WrongGPU Model M Super Resolution status
        var hasWgRt = RrLibraries.HasWrongGpuRuntime(_cnfRoot);
        var hasModelM = RrLibraries.HasWrongGpuModelM(_cnfRoot);
        var hasDlssSr = File.Exists(RrLibraries.DlssSrPath(_cnfRoot));
        if (hasWgRt && hasModelM)
        {
            WgSrBadge.Foreground = (Brush)FindResource("AccentGreen");
            WgSrBadge.Text = "✓ Model M ready";
        }
        else if (hasWgRt && hasDlssSr)
        {
            WgSrBadge.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#93C5FD"));
            WgSrBadge.Text = "DLL ready — click Convert";
        }
        else if (hasWgRt)
        {
            WgSrBadge.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
            WgSrBadge.Text = "⚠ Needs Model M model.wgcm";
        }
        else
        {
            WgSrBadge.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
            WgSrBadge.Text = "⚠ Download WrongGPU first";
        }

        // WrongGPU DLSS-RR status
        var hasWgModel = RrLibraries.HasWrongGpuModel(_cnfRoot);
        var hasDlssd = File.Exists(RrLibraries.DlssdPath(_cnfRoot));
        if (hasWgRt && hasWgModel)
        {
            WgRrBadge.Foreground = (Brush)FindResource("AccentGreen");
            WgRrBadge.Text = "✓ Runtime + Preset F model ready";
        }
        else if (hasWgRt && hasDlssd)
        {
            WgRrBadge.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#93C5FD"));
            WgRrBadge.Text = "Runtime & DLL ready — click Convert";
        }
        else if (hasWgRt)
        {
            WgRrBadge.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
            WgRrBadge.Text = "⚠ Runtime ready — needs model.wgcm";
        }
        else
        {
            WgRrBadge.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FDE047"));
            WgRrBadge.Text = "⚠ Download WrongGPU first";
        }
    }

    private void Card_MouseLeftButtonDown(object sender, MouseButtonEventArgs e)
    {
        if (e.ButtonState == MouseButtonState.Pressed)
        {
            try { DragMove(); } catch (InvalidOperationException) { }
        }
    }

    private void DoneButton_Click(object sender, RoutedEventArgs e)
    {
        if (_busy) return;
        NrEnabled = NeuralCheck.IsChecked == true;
        NrScale = SelectedTag(NrScaleBox);
        WrongGpuSr = WrongGpuSrCheck.IsChecked == true;
        RrMode = SelectedTag(RayReconBox);
        DlssFg = SelectedTag(DlssFgBox);
        DlssgModel = SelectedTag(DlssgModelBox);
        // larp only loads the host when DLSS frame generation is picked (LARP_DLSSG=1), so Backend stays dlssg.
        try { if (DlssgLibraries.HasHost(_cnfRoot)) DlssgLibraries.WriteIni(_cnfRoot, true, DlssgModel); }
        catch (IOException) { }
        DialogResult = true;
        Close();
    }

    private void WrongGpuSrCheck_Changed(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        RefreshAll();
    }

    private async Task<string?> DownloadDlssSrRuntimeAsync()
    {
        if (_busy) return null;
        _busy = true;
        RefreshAll();
        try
        {
            SetStatus("Downloading official NVIDIA DLSS 310.9.16 (56 MB)… 0%", "#38BDF8");
            var prog = new Progress<int>(pct => SetStatus($"Downloading nvngx_dlss.dll (310.9.16)… {pct}%", "#38BDF8"));
            var path = await RrLibraries.DownloadDlssSrAsync(_cnfRoot, prog);
            SetStatus("✓ Downloaded nvngx_dlss.dll (310.9.16, verified) — click Find & Convert Model M.", "#4ADE80");
            return path;
        }
        catch (Exception ex)
        {
            SetStatus("✕ DLSS SR download failed: " + ex.Message.Split('\n')[0], "#FB7185");
            return null;
        }
        finally
        {
            _busy = false;
            RefreshAll();
        }
    }

    private async void SrDownloadDlssButton_Click(object sender, RoutedEventArgs e)
    {
        await DownloadDlssSrRuntimeAsync();
    }

    private async void SrConvertModelMButton_Click(object sender, RoutedEventArgs e)
    {
        if (_busy) return;
        if (!await EnsureWrongGpuAsync()) return;

        var gameDll = RrLibraries.FindGameDlssSrDll();
        var downloadedDll = RrLibraries.DlssSrPath(_cnfRoot);
        var detectedLine = gameDll != null ? $"\n✓ Detected on your PC: {gameDll}\n" : "\n";

        var choice = MessageBox.Show(
            "Choose where to get nvngx_dlss.dll (v310.5+) for WrongGPU DLSS Model M Super Resolution:\n\n" +
            "• From a Game on Your PC (War Thunder, Cyberpunk 2077, etc.):\n" +
            "  Pick any nvngx_dlss.dll v310.5+ already installed on your PC." +
            detectedLine + "\n" +
            "• 1-Click Official Download (NVIDIA DLSS 310.9.16 SDK — 56 MB):\n" +
            "  Downloads signed nvngx_dlss.dll directly into nvidia-dlss\\ and converts it locally into model-m\\model.wgcm.\n\n" +
            "YES — browse & convert a local nvngx_dlss.dll\n" +
            "NO — download 310.9.16 nvngx_dlss.dll and convert automatically",
            "KittyGasm-More Orgasmic — DLSS Model M Source",
            MessageBoxButton.YesNoCancel,
            MessageBoxImage.Information);

        if (choice == MessageBoxResult.Cancel) return;

        string? selectedDll;
        if (choice == MessageBoxResult.No)
        {
            selectedDll = File.Exists(downloadedDll) ? downloadedDll : await DownloadDlssSrRuntimeAsync();
            if (selectedDll == null) return;
        }
        else
        {
            var dlg = new Microsoft.Win32.OpenFileDialog
            {
                Title = "Select nvngx_dlss.dll (v310.5+ from a game or nvidia-dlss\\)",
                Filter = "DLSS Super Resolution (nvngx_dlss.dll)|nvngx_dlss.dll|DLL files (*.dll)|*.dll",
                CheckFileExists = true,
            };
            var preferred = gameDll ?? (File.Exists(downloadedDll) ? downloadedDll : null);
            if (preferred != null)
            {
                dlg.InitialDirectory = Path.GetDirectoryName(preferred);
                dlg.FileName = Path.GetFileName(preferred);
            }
            if (dlg.ShowDialog(this) != true) return;
            selectedDll = dlg.FileName;
        }

        _busy = true;
        RefreshAll();
        SetStatus("Copying & converting " + Path.GetFileName(selectedDll) + " into Model M model.wgcm…", "#38BDF8");
        try
        {
            var localDll = DlssGameImporter.CopyDllToKittyStorage(selectedDll, RrLibraries.DlssSrPath(_cnfRoot));
            var (ok, output) = await RrLibraries.ConvertDlssSrModelMAsync(_cnfRoot, localDll);
            if (!ok)
            {
                SetStatus("✕ Model M conversion failed (needs nvngx_dlss.dll v310.5+).", "#FB7185");
                MessageBox.Show(
                    "WrongGPU could not convert:\n" + selectedDll +
                    "\n\nMake sure the file is nvngx_dlss.dll version 310.5 or newer." +
                    (string.IsNullOrEmpty(output) ? "" : "\n\n" + output),
                    "KittyGasm-More Orgasmic — WrongGPU Model M", MessageBoxButton.OK, MessageBoxImage.Warning);
            }
            else
            {
                SetStatus("✓ WrongGPU DLSS Model M ready!", "#4ADE80");
            }
        }
        catch (Exception ex)
        {
            SetStatus("✕ Model M conversion failed: " + ex.Message.Split('\n')[0], "#FB7185");
        }
        finally
        {
            _busy = false;
            RefreshAll();
        }
    }

    private void RayReconBox_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_loading) return;
        RefreshAll();
    }

    // -------------------------------------------------------------------------
    // Unified DLSS Game Folder Scanner & Importer
    // -------------------------------------------------------------------------

    private async void ImportGameButton_Click(object sender, RoutedEventArgs e)
    {
        if (_busy) return;

        var dlg = new Microsoft.Win32.OpenFolderDialog
        {
            Title = "Select a DLSS 5 / DLSS game folder (e.g. War Thunder)",
        };
        if (_detectedGameDir != null && Directory.Exists(_detectedGameDir))
            dlg.InitialDirectory = _detectedGameDir;
        if (dlg.ShowDialog(this) != true) return;

        _busy = true;
        RefreshAll();
        SetStatus("Scanning game folder for DLSS files…", "#38BDF8");
        DlssGameScanResult scan;
        try
        {
            scan = await Task.Run(() => DlssGameImporter.ScanGameFolder(dlg.FolderName));
        }
        finally
        {
            _busy = false;
            RefreshAll();
        }

        if (scan.FoundCount == 0)
        {
            SetStatus("No DLSS DLLs found in selected folder.", "#FDE047");
            MessageBox.Show(
                "No DLSS files were found in:\n" + dlg.FolderName +
                "\n\nSearched up to 6 folders deep for:\n• nvngx_dlssnr.dll\n• nvngx_dlss.dll\n• nvngx_dlssd.dll\n• nvngx_dlssg.dll",
                "KittyGasm-More Orgasmic — Scan Game Folder", MessageBoxButton.OK, MessageBoxImage.Information);
            return;
        }

        var foundLines = new List<string>();
        if (scan.DlssNrPath != null)
            foundLines.Add($"• DLSS 5 NR (nvngx_dlssnr.dll, v{DlssGameImporter.GetFileVersionLabel(scan.DlssNrPath)}): {Path.GetRelativePath(scan.RootDir, scan.DlssNrPath)}");
        if (scan.DlssSrPath != null)
            foundLines.Add($"• DLSS SR Model M (nvngx_dlss.dll, v{DlssGameImporter.GetFileVersionLabel(scan.DlssSrPath)}): {Path.GetRelativePath(scan.RootDir, scan.DlssSrPath)}");
        if (scan.DlssRrPath != null)
            foundLines.Add($"• DLSS Ray Reconstruction (nvngx_dlssd.dll, v{DlssGameImporter.GetFileVersionLabel(scan.DlssRrPath)}): {Path.GetRelativePath(scan.RootDir, scan.DlssRrPath)}");
        if (scan.DlssFgPath != null)
            foundLines.Add($"• DLSS Frame Gen (nvngx_dlssg.dll, v{DlssGameImporter.GetFileVersionLabel(scan.DlssFgPath)}): {Path.GetRelativePath(scan.RootDir, scan.DlssFgPath)}");

        var confirm = MessageBox.Show(
            $"Found {scan.FoundCount} DLSS file(s) in:\n{scan.RootDir}\n\n" +
            string.Join("\n", foundLines) +
            "\n\nKittyGasm will copy these files into its own nvidia-dlss\\ folder, extract/convert them, and inject them so you can uninstall the source game afterward.\n\nProceed?",
            "KittyGasm-More Orgasmic — Import DLSS Files",
            MessageBoxButton.YesNo,
            MessageBoxImage.Question);
        if (confirm != MessageBoxResult.Yes) return;

        var results = new List<string>();
        _busy = true;
        RefreshAll();
        try
        {
            if (scan.DlssNrPath != null)
            {
                try
                {
                    SetStatus("Copying nvngx_dlssnr.dll into KittyGasm-More Orgasmic storage…", "#38BDF8");
                    var copiedNr = DlssGameImporter.CopyDllToKittyStorage(scan.DlssNrPath, NrLibraries.RuntimePath(_cnfRoot));
                    if (!NrLibraries.IsRuntimeCurrent(_cnfRoot))
                    {
                        SetStatus($"Downloading DLSS 5 runtime ({NrLibraries.DownloadSize})… 0%", "#38BDF8");
                        await NrLibraries.DownloadAsync(_cnfRoot, new Progress<int>(p =>
                            SetStatus($"Downloading DLSS 5 runtime ({NrLibraries.DownloadSize})… {p}%", "#38BDF8")));
                    }
                    else if (!NrLibraries.IsExtractorCurrent(_cnfRoot))
                    {
                        SetStatus("Updating DLSS 5 model extractor… 0%", "#38BDF8");
                        await NrLibraries.DownloadExtractorAsync(_cnfRoot, new Progress<int>(p =>
                            SetStatus($"Updating DLSS 5 model extractor… {p}%", "#38BDF8")));
                    }
                    SetStatus("Extracting DLSS 5 model from local copy…", "#38BDF8");
                    var (ok, output) = await DlssGameImporter.ExtractDlssNrModelAsync(_cnfRoot, copiedNr);
                    results.Add(ok
                        ? "✓ DLSS 5 NR: copied to nvidia-dlss\\ & model extracted"
                        : "✕ DLSS 5 NR: copied, but extraction failed" + (string.IsNullOrEmpty(output) ? "" : $" ({output.Split('\n')[0]})"));
                }
                catch (Exception ex)
                {
                    results.Add("✕ DLSS 5 NR: " + ex.Message.Split('\n')[0]);
                }
            }

            if (scan.DlssSrPath != null || scan.DlssRrPath != null)
            {
                var wrongGpuReady = RrLibraries.WrongGpuExe(_cnfRoot) != null && RrLibraries.HasWrongGpuRuntime(_cnfRoot);
                if (!wrongGpuReady)
                {
                    try
                    {
                        SetStatus("Downloading WrongGPU v0.6.5 (MIT, 88 MB)… 0%", "#38BDF8");
                        await RrLibraries.DownloadWrongGpuAsync(_cnfRoot, new Progress<int>(p =>
                            SetStatus($"Downloading WrongGPU v0.6.5… {p}%", "#38BDF8")));
                        wrongGpuReady = RrLibraries.WrongGpuExe(_cnfRoot) != null;
                    }
                    catch (Exception ex)
                    {
                        results.Add("✕ WrongGPU download: " + ex.Message.Split('\n')[0]);
                    }
                }

                if (scan.DlssSrPath != null && wrongGpuReady)
                {
                    try
                    {
                        SetStatus("Copying nvngx_dlss.dll & converting Model M…", "#38BDF8");
                        var copiedSr = DlssGameImporter.CopyDllToKittyStorage(scan.DlssSrPath, RrLibraries.DlssSrPath(_cnfRoot));
                        var (ok, output) = await RrLibraries.ConvertDlssSrModelMAsync(_cnfRoot, copiedSr);
                        results.Add(ok
                            ? "✓ DLSS SR (Model M): copied to nvidia-dlss\\ & converted"
                            : "✕ DLSS SR (Model M): copied, conversion failed" + (string.IsNullOrEmpty(output) ? "" : $" ({output.Split('\n')[0]})"));
                    }
                    catch (Exception ex)
                    {
                        results.Add("✕ DLSS SR (Model M): " + ex.Message.Split('\n')[0]);
                    }
                }

                if (scan.DlssRrPath != null && wrongGpuReady)
                {
                    try
                    {
                        SetStatus("Copying nvngx_dlssd.dll & converting Preset F…", "#38BDF8");
                        var copiedRr = DlssGameImporter.CopyDllToKittyStorage(scan.DlssRrPath, RrLibraries.DlssdPath(_cnfRoot));
                        var (ok, output) = await RrLibraries.ConvertDlssdAsync(_cnfRoot, copiedRr);
                        results.Add(ok
                            ? "✓ DLSS-RR (Preset F): copied to nvidia-dlss\\ & converted"
                            : "✕ DLSS-RR (Preset F): copied, conversion failed" + (string.IsNullOrEmpty(output) ? "" : $" ({output.Split('\n')[0]})"));
                    }
                    catch (Exception ex)
                    {
                        results.Add("✕ DLSS-RR (Preset F): " + ex.Message.Split('\n')[0]);
                    }
                }
            }

            if (scan.DlssFgPath != null)
            {
                try
                {
                    SetStatus("Copying nvngx_dlssg.dll into KittyGasm-More Orgasmic storage…", "#38BDF8");
                    DlssGameImporter.StageDlssgDllToKittyStorage(_cnfRoot, scan.DlssFgPath);
                    if (_arch == null)
                    {
                        results.Add("✓ DLSS-G: copied to nvidia-dlss\\ (kernel translation requires RX 7000 / RX 9000)");
                    }
                    else
                    {
                        if (!DlssgLibraries.HasHost(_cnfRoot))
                        {
                            SetStatus("Downloading d4r DLSS-G host… 0%", "#38BDF8");
                            await DlssgLibraries.DownloadD4rAsync(_cnfRoot, new Progress<int>(p =>
                                SetStatus($"Downloading d4r DLSS-G host… {p}%", "#38BDF8")));
                        }
                        else if (!DlssgLibraries.HasPatchedHost(_cnfRoot))
                        {
                            SetStatus("Updating d4r DLSS-G host for AMD stability… 0%", "#38BDF8");
                            await DlssgLibraries.ApplyHostFixAsync(_cnfRoot, new Progress<int>(p =>
                                SetStatus($"Updating d4r DLSS-G host for AMD stability… {p}%", "#38BDF8")));
                        }
                        if (!File.Exists(DlssgLibraries.FullDll(_cnfRoot)) || !File.Exists(DlssgLibraries.LiteDll(_cnfRoot)))
                        {
                            SetStatus("Downloading companion DLSS-G DLL… 0%", "#38BDF8");
                            await DlssgLibraries.DownloadModelsAsync(_cnfRoot, new Progress<int>(p =>
                                SetStatus($"Downloading companion DLSS-G DLL… {p}%", "#38BDF8")));
                        }
                        var status = new Progress<string>(s => SetStatus(s, "#38BDF8"));
                        var (ok, output) = await DlssgLibraries.SetupAsync(_cnfRoot, _arch, SelectedTag(DlssgModelBox), null, status);
                        results.Add(ok
                            ? "✓ DLSS-G: copied to nvidia-dlss\\ & kernels translated"
                            : "✕ DLSS-G: copied, kernel setup failed" + (string.IsNullOrEmpty(output) ? "" : $" ({output.Split('\n')[0]})"));
                    }
                }
                catch (Exception ex)
                {
                    results.Add("✕ DLSS-G: " + ex.Message.Split('\n')[0]);
                }
            }

            var anyFailure = results.Any(r => r.StartsWith("✕", StringComparison.Ordinal));
            SetStatus(anyFailure ? "Import finished with warnings — see summary." : "✓ All detected DLSS files copied & imported independently!",
                anyFailure ? "#FDE047" : "#4ADE80");
            MessageBox.Show(
                "Import summary:\n\n" + string.Join("\n", results) +
                "\n\nAll imported files now live inside KittyGasm-More Orgasmic's own folder; you can safely uninstall the source game.",
                "KittyGasm-More Orgasmic — DLSS Import Complete",
                MessageBoxButton.OK,
                anyFailure ? MessageBoxImage.Warning : MessageBoxImage.Information);
        }
        finally
        {
            _busy = false;
            RefreshAll();
        }
    }

    // -------------------------------------------------------------------------
    // DLSS 5 Neural Rendering handlers
    // -------------------------------------------------------------------------

    private async void NeuralCheck_Checked(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        if (!await EnsureNrFilesAsync())
        {
            NeuralCheck.IsChecked = false;
            RefreshAll();
            return;
        }
        RefreshAll();
        if (!NrModelPresent())
        {
            SetStatus(File.Exists(NrLibraries.RuntimePath(_cnfRoot))
                ? "DLSS 5 ready — click Find & Inject Runtime to extract the model."
                : "DLSS 5 ready — click Download Runtime or Find & Inject Runtime.");
        }
    }

    private void NeuralCheck_Unchecked(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        RefreshAll();
    }

    private async Task<bool> EnsureNrFilesAsync()
    {
        var hasCurrentRuntime = NrLibraries.IsRuntimeCurrent(_cnfRoot);
        var hasExtractor = NrLibraries.IsExtractorCurrent(_cnfRoot);
        if (hasCurrentRuntime && hasExtractor) return true;
        if (_busy) return false;
        _busy = true;
        RefreshAll();
        try
        {
            if (hasCurrentRuntime)
            {
                SetStatus("Updating DLSS 5 model extractor… 0%", "#38BDF8");
                var prog = new Progress<int>(p => SetStatus($"Updating DLSS 5 model extractor… {p}%", "#38BDF8"));
                await NrLibraries.DownloadExtractorAsync(_cnfRoot, prog);
                SetStatus("✓ DLSS 5 model extractor updated (SHA-256 verified).", "#4ADE80");
                return File.Exists(NrDll) && File.Exists(NrExtractor);
            }
            var verb = File.Exists(NrDll) ? "Updating" : "Downloading";
            SetStatus($"{verb} DLSS 5 for AMD (RX 7000 / RX 9000, {NrLibraries.DownloadSize})… 0%", "#38BDF8");
            var zprog = new Progress<int>(p => SetStatus($"{verb} DLSS 5 for AMD (RX 7000 / RX 9000, {NrLibraries.DownloadSize})… {p}%", "#38BDF8"));
            await NrLibraries.DownloadAsync(_cnfRoot, zprog);
            SetStatus("✓ DLSS 5 for AMD (RX 7000 / RX 9000) installed (SHA-256 verified).", "#4ADE80");
            return File.Exists(NrDll) && File.Exists(NrExtractor);
        }
        catch (Exception ex)
        {
            SetStatus("✕ DLSS 5 download failed: " + ex.Message.Split('\n')[0], "#FB7185");
            return false;
        }
        finally
        {
            _busy = false;
            RefreshAll();
        }
    }

    private async Task<string?> DownloadNrRuntimeAsync()
    {
        if (_busy) return null;
        _busy = true;
        RefreshAll();
        SetStatus($"Downloading {NrLibraries.RuntimeFileName} from Hugging Face…", "#38BDF8");
        try
        {
            var prog = new Progress<string>(msg => SetStatus(msg, "#38BDF8"));
            return await NrLibraries.DownloadRuntimeAsync(_cnfRoot, prog);
        }
        catch (Exception ex)
        {
            SetStatus("✕ Runtime download failed: " + ex.Message.Split('\n')[0], "#FB7185");
            return null;
        }
        finally
        {
            _busy = false;
            RefreshAll();
        }
    }

    private async void NrDownloadRuntimeButton_Click(object sender, RoutedEventArgs e)
    {
        var saved = await DownloadNrRuntimeAsync();
        if (saved != null)
            SetStatus($"✓ Downloaded {Path.GetFileName(saved)} — click Find & Inject Runtime.", "#4ADE80");
    }

    private static string? FindWarThunderNrDll()
    {
        var suffixes = new[]
        {
            @"Program Files (x86)\Steam\steamapps\common\War Thunder\win64\nvngx_dlssnr.dll",
            @"SteamLibrary\steamapps\common\War Thunder\win64\nvngx_dlssnr.dll",
            @"Steam\steamapps\common\War Thunder\win64\nvngx_dlssnr.dll",
            @"Games\War Thunder\win64\nvngx_dlssnr.dll",
        };
        foreach (var drive in DriveInfo.GetDrives())
        {
            if (!drive.IsReady || drive.DriveType != DriveType.Fixed) continue;
            foreach (var rel in suffixes)
            {
                var candidate = Path.Combine(drive.RootDirectory.FullName, rel);
                if (File.Exists(candidate)) return candidate;
            }
        }
        return null;
    }

    private async void NrInjectRuntimeButton_Click(object sender, RoutedEventArgs e)
    {
        if (_busy) return;
        if (!await EnsureNrFilesAsync()) return;

        var warThunderDll = FindWarThunderNrDll();
        var hfDll = NrLibraries.RuntimePath(_cnfRoot);
        var detectedLine = warThunderDll != null ? $"\n✓ Detected on your PC: {warThunderDll}\n" : "\n";

        var choice = MessageBox.Show(
            "Choose where to get nvngx_dlssnr.dll for DLSS 5 Neural Rendering:\n\n" +
            "• Newer, Faster Small Model (310.9.16 — Recommended):\n" +
            "  Included with free-to-play War Thunder on Steam at:\n" +
            "  Steam\\steamapps\\common\\War Thunder\\win64\\nvngx_dlssnr.dll" +
            detectedLine + "\n" +
            "• Original Model (310.8.0 — 1-Click Download):\n" +
            "  Download nvngx_dlssnr.dll directly from Hugging Face into nvidia-dlss\\.\n\n" +
            "YES — browse & extract a local nvngx_dlssnr.dll\n" +
            "NO — download from Hugging Face and extract automatically",
            "KittyGasm-More Orgasmic — DLSS 5 Model Source",
            MessageBoxButton.YesNoCancel,
            MessageBoxImage.Information);

        if (choice == MessageBoxResult.Cancel) return;

        string? selectedDll;
        if (choice == MessageBoxResult.No)
        {
            selectedDll = await DownloadNrRuntimeAsync();
            if (selectedDll == null) return;
        }
        else
        {
            var dlg = new Microsoft.Win32.OpenFileDialog
            {
                Title = "Select nvngx_dlssnr.dll (War Thunder win64 = 310.9.16 Small Model, or nvidia-dlss\\)",
                Filter = "DLSS 5 Neural Rendering (nvngx_dlssnr.dll)|nvngx_dlssnr.dll|DLL files (*.dll)|*.dll",
                CheckFileExists = true,
            };
            var preferred = warThunderDll ?? (File.Exists(hfDll) ? hfDll : null);
            if (preferred != null)
            {
                dlg.InitialDirectory = Path.GetDirectoryName(preferred);
                dlg.FileName = Path.GetFileName(preferred);
            }
            if (dlg.ShowDialog(this) != true) return;
            selectedDll = dlg.FileName;
        }

        _busy = true;
        RefreshAll();
        SetStatus("Copying & extracting DLSS 5 model from " + Path.GetFileName(selectedDll) + "…", "#38BDF8");
        try
        {
            var localDll = DlssGameImporter.CopyDllToKittyStorage(selectedDll, NrLibraries.RuntimePath(_cnfRoot));
            var (ok, output) = await DlssGameImporter.ExtractDlssNrModelAsync(_cnfRoot, localDll);
            if (!ok)
            {
                SetStatus("✕ DLSS 5 extraction failed.", "#FB7185");
                MessageBox.Show(
                    "Could not extract DLSS 5 from:\n" + selectedDll +
                    (string.IsNullOrEmpty(output) ? "" : "\n\n" + output),
                    "KittyGasm-More Orgasmic — DLSS 5", MessageBoxButton.OK, MessageBoxImage.Warning);
            }
            else
            {
                SetStatus("✓ DLSS 5 model copied & extracted independently!", "#4ADE80");
            }
        }
        catch (Exception ex)
        {
            SetStatus("✕ DLSS 5 extraction failed: " + ex.Message.Split('\n')[0], "#FB7185");
        }
        finally
        {
            _busy = false;
            RefreshAll();
        }
    }

    // -------------------------------------------------------------------------
    // Ray Reconstruction / Ray Regeneration handlers
    // -------------------------------------------------------------------------

    private async void RrDownloadFsrButton_Click(object sender, RoutedEventArgs e)
    {
        if (_busy) return;
        _busy = true;
        RefreshAll();
        try
        {
            SetStatus("Downloading AMD FSR Ray Regeneration (9 MB)… 0%", "#38BDF8");
            var prog = new Progress<int>(pct => SetStatus($"Downloading AMD FSR Ray Regeneration… {pct}%", "#38BDF8"));
            await RrLibraries.DownloadFsrDenoiserAsync(_cnfRoot, prog);
            SetStatus("✓ AMD FSR Ray Regeneration installed (SHA-256 verified) in bin\\fsr\\.", "#4ADE80");
        }
        catch (Exception ex)
        {
            SetStatus("✕ FSR-RR download failed: " + ex.Message.Split('\n')[0], "#FB7185");
        }
        finally
        {
            _busy = false;
            RefreshAll();
        }
    }

    private async Task<bool> EnsureWrongGpuAsync()
    {
        if (RrLibraries.WrongGpuExe(_cnfRoot) != null && RrLibraries.HasWrongGpuRuntime(_cnfRoot))
            return true;
        if (_busy) return false;
        _busy = true;
        RefreshAll();
        try
        {
            SetStatus("Downloading WrongGPU v0.6.5 (MIT, 88 MB)… 0%", "#38BDF8");
            var prog = new Progress<int>(pct => SetStatus($"Downloading WrongGPU v0.6.5… {pct}%", "#38BDF8"));
            var (_, extracted) = await RrLibraries.DownloadWrongGpuAsync(_cnfRoot, prog);
            SetStatus(
                extracted
                    ? "✓ WrongGPU v0.6.5 installed & wronggpu_runtime.dll extracted!"
                    : "✓ WrongGPU v0.6.5 downloaded to bin\\wronggpu\\.",
                "#4ADE80");
            return RrLibraries.WrongGpuExe(_cnfRoot) != null;
        }
        catch (Exception ex)
        {
            SetStatus("✕ WrongGPU download failed: " + ex.Message.Split('\n')[0], "#FB7185");
            return false;
        }
        finally
        {
            _busy = false;
            RefreshAll();
        }
    }

    private async void RrGetWrongGpuButton_Click(object sender, RoutedEventArgs e)
    {
        await EnsureWrongGpuAsync();
    }

    private async Task<string?> DownloadDlssdRuntimeAsync()
    {
        if (_busy) return null;
        _busy = true;
        RefreshAll();
        try
        {
            SetStatus("Downloading official NVIDIA DLSS-RR 310.9.16 (46 MB)… 0%", "#38BDF8");
            var prog = new Progress<int>(pct => SetStatus($"Downloading nvngx_dlssd.dll (310.9.16)… {pct}%", "#38BDF8"));
            var path = await RrLibraries.DownloadDlssdAsync(_cnfRoot, prog);
            SetStatus("✓ Downloaded nvngx_dlssd.dll (310.9.16, verified) — click Find & Convert DLL.", "#4ADE80");
            return path;
        }
        catch (Exception ex)
        {
            SetStatus("✕ DLSS-RR DLL download failed: " + ex.Message.Split('\n')[0], "#FB7185");
            return null;
        }
        finally
        {
            _busy = false;
            RefreshAll();
        }
    }

    private async void RrDownloadDlssdButton_Click(object sender, RoutedEventArgs e)
    {
        await DownloadDlssdRuntimeAsync();
    }

    private async void RrConvertDlssdButton_Click(object sender, RoutedEventArgs e)
    {
        if (_busy) return;
        if (!await EnsureWrongGpuAsync()) return;

        var gameDll = RrLibraries.FindGameDlssdDll();
        var downloadedDll = RrLibraries.DlssdPath(_cnfRoot);
        var detectedLine = gameDll != null ? $"\n✓ Detected on your PC: {gameDll}\n" : "\n";

        var choice = MessageBox.Show(
            "Choose where to get nvngx_dlssd.dll (v310.7+) for WrongGPU DLSS-RR Preset F:\n\n" +
            "• From a Game on Your PC (War Thunder, Cyberpunk 2077, Portal RTX, etc.):\n" +
            "  Pick any nvngx_dlssd.dll v310.7+ already installed on your PC." +
            detectedLine + "\n" +
            "• 1-Click Official Download (NVIDIA DLSS 310.9.16 SDK — 46 MB):\n" +
            "  Downloads signed nvngx_dlssd.dll directly into nvidia-dlss\\ and converts it locally into model.wgcm.\n\n" +
            "YES — browse & convert a local nvngx_dlssd.dll\n" +
            "NO — download 310.9.16 nvngx_dlssd.dll and convert automatically",
            "KittyGasm-More Orgasmic — DLSS-RR Model Source",
            MessageBoxButton.YesNoCancel,
            MessageBoxImage.Information);

        if (choice == MessageBoxResult.Cancel) return;

        string? selectedDll;
        if (choice == MessageBoxResult.No)
        {
            selectedDll = RrLibraries.HasVerifiedDlssd(_cnfRoot) ? downloadedDll : await DownloadDlssdRuntimeAsync();
            if (selectedDll == null) return;
        }
        else
        {
            var dlg = new Microsoft.Win32.OpenFileDialog
            {
                Title = "Select nvngx_dlssd.dll (v310.7+ from a game or nvidia-dlss\\)",
                Filter = "DLSS Ray Reconstruction (nvngx_dlssd.dll)|nvngx_dlssd.dll|DLL files (*.dll)|*.dll",
                CheckFileExists = true,
            };
            var preferred = gameDll ?? (File.Exists(downloadedDll) ? downloadedDll : null);
            if (preferred != null)
            {
                dlg.InitialDirectory = Path.GetDirectoryName(preferred);
                dlg.FileName = Path.GetFileName(preferred);
            }
            if (dlg.ShowDialog(this) != true) return;
            selectedDll = dlg.FileName;
        }

        _busy = true;
        RefreshAll();
        SetStatus("Copying & converting " + Path.GetFileName(selectedDll) + " into Preset F model.wgcm…", "#38BDF8");
        try
        {
            var localDll = DlssGameImporter.CopyDllToKittyStorage(selectedDll, RrLibraries.DlssdPath(_cnfRoot));
            var (ok, output) = await RrLibraries.ConvertDlssdAsync(_cnfRoot, localDll);
            if (!ok)
            {
                SetStatus("✕ Conversion failed (needs nvngx_dlssd.dll v310.7+).", "#FB7185");
                MessageBox.Show(
                    "WrongGPU could not convert:\n" + selectedDll +
                    "\n\nMake sure the file is nvngx_dlssd.dll version 310.7 or newer." +
                    (string.IsNullOrEmpty(output) ? "" : "\n\n" + output),
                    "KittyGasm-More Orgasmic — WrongGPU DLSS-RR", MessageBoxButton.OK, MessageBoxImage.Warning);
            }
            else
            {
                SetStatus("✓ WrongGPU DLSS-RR Preset F model.wgcm (310.9.16) ready!", "#4ADE80");
            }
        }
        catch (Exception ex)
        {
            SetStatus("✕ Conversion failed: " + ex.Message.Split('\n')[0], "#FB7185");
        }
        finally
        {
            _busy = false;
            RefreshAll();
        }
    }
}

public partial class DlssWindow
{
    private void RefreshDlssg()
    {
        var hasHost = DlssgLibraries.HasHost(_cnfRoot);
        var hasPatchedHost = hasHost && DlssgLibraries.HasPatchedHost(_cnfRoot);
        var hasDlls = File.Exists(DlssgLibraries.FullDll(_cnfRoot)) && File.Exists(DlssgLibraries.LiteDll(_cnfRoot));
        string text, color;
        if (_arch == null) { text = "⚠ Needs RX 7000 / RX 9000"; color = "#FB7185"; }
        else if (DlssgLibraries.IsReady(_cnfRoot, _arch) && hasPatchedHost) { text = $"✓ DLSS-G ready ({(_arch == "gfx12" ? "RDNA 4" : "RDNA 3")})"; color = "#4ADE80"; }
        else if (DlssgLibraries.IsReady(_cnfRoot, _arch)) { text = "⚠ Host update ready (auto on Play)"; color = "#FDE047"; }
        else if (!hasHost) { text = "⚠ Needs d4r host"; color = "#FDE047"; }
        else if (!hasDlls) { text = "⚠ Needs nvngx_dlssg.dll"; color = "#FDE047"; }
        else { text = "DLLs ready — click Setup"; color = "#93C5FD"; }
        DlssgBadge.Text = text;
        DlssgBadge.Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString(color));
        DlssgGetHostButton.Content = hasPatchedHost
            ? "✓ d4r host installed"
            : hasHost
                ? "⬇ Update d4r host (0.6 MB)"
                : "⬇ Get d4r DLSS-G (290 MB)";
        DlssgDownloadButton.Content = hasDlls ? "✓ DLSS-G DLLs" : "⬇ Download DLSS-G DLLs";
    }

    private void DlssFgBox_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_loading || DlssgBadge == null) return;
        if (SelectedTag(DlssFgBox) != "off" && !DlssgLibraries.IsReady(_cnfRoot, _arch))
            SetStatus("DLSS-G isn't set up yet — use the buttons below (it falls back to no frame gen until then).", "#FDE047");
    }

    private async Task<bool> RunDlssgStepAsync(string label, Func<IProgress<int>, Task> step)
    {
        if (_busy) return false;
        _busy = true;
        RefreshAll();
        try
        {
            await step(new Progress<int>(p => SetStatus($"{label}… {p}%", "#38BDF8")));
            return true;
        }
        catch (Exception ex)
        {
            SetStatus($"✕ {label} failed: " + ex.Message.Split('\n')[0], "#FB7185");
            return false;
        }
        finally
        {
            _busy = false;
            RefreshAll();
        }
    }

    private async Task<bool> EnsureD4rAsync()
    {
        if (DlssgLibraries.HasPatchedHost(_cnfRoot)) return true;
        if (DlssgLibraries.HasHost(_cnfRoot))
        {
            var patched = await RunDlssgStepAsync("Updating d4r DLSS-G host for AMD stability", p => DlssgLibraries.ApplyHostFixAsync(_cnfRoot, p));
            if (patched) SetStatus("✓ d4r DLSS-G host updated in bin\\d4r\\.", "#4ADE80");
            return patched && DlssgLibraries.HasPatchedHost(_cnfRoot);
        }
        var ok = await RunDlssgStepAsync("Downloading d4r DLSS-G host", p => DlssgLibraries.DownloadD4rAsync(_cnfRoot, p));
        if (ok) SetStatus("✓ d4r DLSS-G host installed in bin\\d4r\\.", "#4ADE80");
        return ok && DlssgLibraries.HasHost(_cnfRoot);
    }

    private async Task<bool> EnsureDlssgDllsAsync()
    {
        if (File.Exists(DlssgLibraries.FullDll(_cnfRoot)) && File.Exists(DlssgLibraries.LiteDll(_cnfRoot))) return true;
        var ok = await RunDlssgStepAsync("Downloading nvngx_dlssg.dll (Full + Lite)", p => DlssgLibraries.DownloadModelsAsync(_cnfRoot, p));
        if (ok) SetStatus("✓ Downloaded nvngx_dlssg.dll 310.7.0 + 310.9.16 (verified).", "#4ADE80");
        return ok;
    }

    private async void DlssgGetHostButton_Click(object sender, RoutedEventArgs e) => await EnsureD4rAsync();

    private async void DlssgDownloadButton_Click(object sender, RoutedEventArgs e) => await EnsureDlssgDllsAsync();

    private async void DlssgSetupButton_Click(object sender, RoutedEventArgs e)
    {
        if (_busy) return;
        if (_arch == null)
        {
            MessageBox.Show("DLSS Frame Generation through d4r runs on AMD RDNA 3 (RX 7000) and RDNA 4 (RX 9000) GPUs only.",
                "KittyGasm-More Orgasmic — DLSS-G", MessageBoxButton.OK, MessageBoxImage.Information);
            return;
        }
        var gameDll = DlssgLibraries.FindGameDlssgDll();
        var detected = gameDll != null ? $"\n✓ Detected on your PC: {gameDll}\n" : "\n";
        var choice = MessageBox.Show(
            "Choose where to get nvngx_dlssg.dll (DLSS Frame Generation, v310.x) for the Full model:\n\n" +
            "• From a Game on Your PC (War Thunder, Cyberpunk 2077, etc.):\n" +
            "  Pick any nvngx_dlssg.dll v310.x already installed on your PC." + detected + "\n" +
            "• 1-Click Official Download (NVIDIA DLSS SDK — 2 × 7 MB):\n" +
            "  310.7.0 (Full) and 310.9.16 (FG Lite), verified, into nvidia-dlss\\.\n\n" +
            "The kernels are then translated for your GPU on this PC (about a minute, once).\n\n" +
            "YES — browse a local nvngx_dlssg.dll\nNO — download from NVIDIA and set up automatically",
            "KittyGasm-More Orgasmic — DLSS-G Source", MessageBoxButton.YesNoCancel, MessageBoxImage.Information);
        if (choice == MessageBoxResult.Cancel) return;

        string? customFull = null;
        if (choice == MessageBoxResult.Yes)
        {
            var dlg = new Microsoft.Win32.OpenFileDialog
            {
                Title = "Select nvngx_dlssg.dll (v310.x from a game)",
                Filter = "DLSS Frame Generation (nvngx_dlssg.dll)|nvngx_dlssg.dll|DLL files (*.dll)|*.dll",
                CheckFileExists = true,
            };
            if (gameDll != null)
            {
                dlg.InitialDirectory = Path.GetDirectoryName(gameDll);
                dlg.FileName = Path.GetFileName(gameDll);
            }
            if (dlg.ShowDialog(this) != true) return;
            customFull = dlg.FileName;
        }

        if (customFull != null)
            DlssGameImporter.StageDlssgDllToKittyStorage(_cnfRoot, customFull);

        if (!await EnsureD4rAsync()) return;
        if (!await EnsureDlssgDllsAsync()) return;

        _busy = true;
        RefreshAll();
        try
        {
            var status = new Progress<string>(s => SetStatus(s, "#38BDF8"));
            var (ok, output) = await DlssgLibraries.SetupAsync(_cnfRoot, _arch, SelectedTag(DlssgModelBox), null, status);
            if (ok)
            {
                SetStatus("✓ DLSS Frame Generation ready — pick DLSS 2x/3x/4x above.", "#4ADE80");
                if (SelectedTag(DlssFgBox) == "off") SelectTag(DlssFgBox, "2x", "off");
            }
            else
            {
                SetStatus("✕ DLSS-G setup failed (see details).", "#FB7185");
                MessageBox.Show("d4r could not set up DLSS Frame Generation:\n\n" +
                    (output.Length > 1500 ? output[^1500..] : output),
                    "KittyGasm-More Orgasmic — DLSS-G", MessageBoxButton.OK, MessageBoxImage.Warning);
            }
        }
        catch (Exception ex)
        {
            SetStatus("✕ DLSS-G setup failed: " + ex.Message.Split('\n')[0], "#FB7185");
        }
        finally
        {
            _busy = false;
            RefreshAll();
        }
    }
}
