using System.IO;
using System.Text;
using System.Windows;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using Microsoft.Win32;

namespace CnfLauncher;

/// <summary>
/// Pill-shaped popup that asks for the game folder and game executable. Shown before the launcher
/// when they are missing or no longer exist, and from the launcher's game-status pill at any time.
/// </summary>
public partial class GameSetupWindow : Window
{
    private static readonly Brush Ok = Hex("#4ADE80");
    private static readonly Brush Bad = Hex("#FB7185");
    private static readonly Brush Warn = Hex("#FDE047");
    private static readonly Brush Muted = Hex("#94A3B8");

    internal GamePaths? Result { get; private set; }

    internal GameSetupWindow(GamePaths current, bool fromLauncher)
    {
        InitializeComponent();
        CancelButton.Content = fromLauncher ? "Cancel" : "Quit";
        SaveButton.Content = fromLauncher ? "Save  ✓" : "Save & Continue  ▶";
        FolderBox.Text = current.GameDir;
        ExeBox.Text = current.GameExe;
        Refresh();
    }

    private string FolderValue => GameSetup.Clean(FolderBox.Text);
    private string ExeValue => GameSetup.Clean(ExeBox.Text);

    private void Path_TextChanged(object sender, System.Windows.Controls.TextChangedEventArgs e) => Refresh();

    private void Refresh()
    {
        if (StatusText == null || SaveButton == null) return; // during InitializeComponent

        var folderErr = GameSetup.FolderError(FolderValue);
        var exeErr = GameSetup.ExeError(ExeValue);

        Mark(FolderMark, FolderPill, folderErr == null, FolderValue.Length == 0);
        Mark(ExeMark, ExePill, exeErr == null, ExeValue.Length == 0);

        SaveButton.IsEnabled = folderErr == null && exeErr == null;

        if (folderErr != null || exeErr != null)
        {
            var empty = FolderValue.Length == 0 && ExeValue.Length == 0;
            SetStatus(empty ? "Choose your game folder to get started." : (folderErr ?? exeErr)!, empty ? Muted : Bad);
        }
        else if (!GameSetup.ExeIsInFolder(new GamePaths(FolderValue, ExeValue)))
        {
            SetStatus("Heads up: the executable isn't inside the game folder. The game loads its data from the executable's own folder.", Warn);
        }
        else
        {
            SetStatus("✓ Game found — ready to play.", Ok);
        }
    }

    private static void Mark(System.Windows.Controls.TextBlock mark, System.Windows.Controls.Border pill, bool ok, bool empty)
    {
        mark.Text = empty ? "" : ok ? "✓ FOUND" : "✕ NOT FOUND";
        mark.Foreground = ok ? Ok : Bad;
        pill.BorderBrush = empty ? Hex("#2C3B52") : ok ? Hex("#1F5137") : Hex("#7F1D3A");
    }

    private void SetStatus(string text, Brush color)
    {
        StatusText.Text = text;
        StatusText.Foreground = color;
        StatusPill.Background = color == Ok ? Hex("#132A1F") : color == Bad ? Hex("#2A1320") : color == Warn ? Hex("#2B260E") : Hex("#151C2B");
        StatusPill.BorderBrush = color == Ok ? Hex("#1F5137") : color == Bad ? Hex("#5B1A30") : color == Warn ? Hex("#5C4D12") : Hex("#2C3B52");
    }

    // --- Pickers ---

    private void BrowseFolder_Click(object sender, RoutedEventArgs e)
    {
        var dlg = new OpenFolderDialog
        {
            Title = "Select your GTA VI game folder (the one with game_scarlett_master.exe)",
            Multiselect = false
        };
        var start = Directory.Exists(FolderValue) ? FolderValue : SafeDir(ExeValue);
        if (start != null) dlg.InitialDirectory = start;

        if (dlg.ShowDialog(this) == true) UseFolder(dlg.FolderName);
    }

    private void BrowseExe_Click(object sender, RoutedEventArgs e)
    {
        var dlg = new OpenFileDialog
        {
            Title = "Select the game executable",
            Filter = "Game executable (*.exe)|*.exe",
            CheckFileExists = true,
            Multiselect = false,
            FileName = GameSetup.DefaultExeName
        };
        var start = Directory.Exists(FolderValue) ? FolderValue : SafeDir(ExeValue);
        if (start != null) dlg.InitialDirectory = start;

        if (dlg.ShowDialog(this) == true) UseExe(dlg.FileName);
    }

    private void UseFolder(string folder)
    {
        FolderBox.Text = folder;
        var stock = Path.Combine(folder, GameSetup.DefaultExeName);
        var current = new GamePaths(folder, ExeValue);
        if (File.Exists(stock) && (GameSetup.ExeError(ExeValue) != null || !GameSetup.ExeIsInFolder(current)))
            ExeBox.Text = stock;
    }

    private void UseExe(string exe)
    {
        ExeBox.Text = exe;
        if (GameSetup.FolderError(FolderValue) != null && SafeDir(exe) is string dir)
            FolderBox.Text = dir;
    }

    private static string? SafeDir(string path)
    {
        try
        {
            var dir = Path.GetDirectoryName(path);
            return !string.IsNullOrEmpty(dir) && Directory.Exists(dir) ? dir : null;
        }
        catch
        {
            return null;
        }
    }

    // --- Drag & drop a folder or .exe onto the popup ---

    private void Window_DragOver(object sender, DragEventArgs e)
    {
        e.Effects = e.Data.GetDataPresent(DataFormats.FileDrop) ? DragDropEffects.Link : DragDropEffects.None;
        e.Handled = true;
    }

    private void Window_Drop(object sender, DragEventArgs e)
    {
        if (e.Data.GetData(DataFormats.FileDrop) is not string[] { Length: > 0 } items) return;
        var item = items[0];
        if (Directory.Exists(item)) UseFolder(item);
        else if (File.Exists(item) && item.EndsWith(".exe", StringComparison.OrdinalIgnoreCase)) UseExe(item);
        else SetStatus("Drop a folder or an .exe file.", Bad);
    }

    // --- Save / cancel / drag ---

    private void Save_Click(object sender, RoutedEventArgs e)
    {
        var paths = new GamePaths(FolderValue, ExeValue);
        try
        {
            GameSetup.Save(paths);
        }
        catch (Exception ex)
        {
            SetStatus("Could not save: " + ex.Message, Bad);
            return;
        }
        Result = paths;
        CloseWith(true);
    }

    private void Cancel_Click(object sender, RoutedEventArgs e) => CloseWith(false);

    private void CloseWith(bool result)
    {
        try { DialogResult = result; }
        catch (InvalidOperationException) { Close(); } // not shown modally
    }

    private void Card_MouseLeftButtonDown(object sender, MouseButtonEventArgs e)
    {
        if (e.ButtonState == MouseButtonState.Pressed)
        {
            try { DragMove(); } catch { }
        }
    }

    private static Brush Hex(string hex)
    {
        var b = new SolidColorBrush((Color)ColorConverter.ConvertFromString(hex));
        b.Freeze();
        return b;
    }

    // --- Automated check: CnfLauncher.exe --verify-setup "<out.png>" ["<game folder>"] ---

    internal static void VerifyToPng(string pngPath, string? sampleFolder)
    {
        var start = sampleFolder == null
            ? GameSetup.Load()
            : new GamePaths(sampleFolder, Path.Combine(sampleFolder, GameSetup.DefaultExeName));
        var w = new GameSetupWindow(start, fromLauncher: false) { ShowInTaskbar = false, Left = -4000, Top = -4000, WindowStartupLocation = WindowStartupLocation.Manual };
        w.Loaded += (_, _) =>
        {
            w.UpdateLayout();
            var rtb = new RenderTargetBitmap((int)Math.Ceiling(w.ActualWidth), (int)Math.Ceiling(w.ActualHeight), 96, 96, PixelFormats.Pbgra32);
            rtb.Render(w);
            Directory.CreateDirectory(Path.GetDirectoryName(Path.GetFullPath(pngPath))!);
            using (var fs = File.Create(pngPath))
            {
                var enc = new PngBitmapEncoder();
                enc.Frames.Add(BitmapFrame.Create(rtb));
                enc.Save(fs);
            }

            var root = (Visual)w.Content;
            string Hit(FrameworkElement el)
            {
                var pt = el.TransformToAncestor(root).Transform(new Point(el.ActualWidth / 2, el.ActualHeight / 2));
                DependencyObject? cur = VisualTreeHelper.HitTest(root, pt)?.VisualHit;
                while (cur != null)
                {
                    if (ReferenceEquals(cur, el)) return $"OK ({pt.X:0},{pt.Y:0})";
                    cur = VisualTreeHelper.GetParent(cur);
                }
                return $"BLOCKED at ({pt.X:0},{pt.Y:0})";
            }

            var report = new StringBuilder();
            report.AppendLine("FolderBox:          " + Hit(w.FolderBox));
            report.AppendLine("BrowseFolderButton: " + Hit(w.BrowseFolderButton));
            report.AppendLine("ExeBox:             " + Hit(w.ExeBox));
            report.AppendLine("BrowseExeButton:    " + Hit(w.BrowseExeButton));
            report.AppendLine("CancelButton:       " + Hit(w.CancelButton));
            report.AppendLine("SaveButton:         " + Hit(w.SaveButton) + $" enabled={w.SaveButton.IsEnabled}");
            report.AppendLine("CloseDot:           " + Hit(w.CloseDot));
            report.AppendLine("Status:             " + w.StatusText.Text);
            File.WriteAllText(Path.ChangeExtension(pngPath, ".txt"), report.ToString());
            w.Close();
        };
        w.ShowDialog();
    }
}
