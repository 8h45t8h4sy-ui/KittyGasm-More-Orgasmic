using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;

namespace CnfLauncher;

public partial class VersionsWindow : Window
{
    private readonly string _cnfRoot;
    private readonly string _buildTxt;
    private readonly Version _installedVersion;
    private readonly string _installedTag;

    private IReadOnlyList<ReleaseInfo> _allReleases = Array.Empty<ReleaseInfo>();
    private bool _busy;
    private CancellationTokenSource? _cts;

    public bool AppliedVersionSwitch { get; private set; }

    public VersionsWindow(string cnfRoot, string buildTxt)
    {
        InitializeComponent();
        _cnfRoot = cnfRoot;
        _buildTxt = buildTxt;
        _installedVersion = Updater.GetInstalledVersion(buildTxt);
        _installedTag = Updater.GetInstalledTag(buildTxt);
        CurrentVersionText.Text = $"Currently installed: {_installedTag}";
        Loaded += async (_, _) => await LoadReleasesAsync();
        Closing += (_, _) => _cts?.Cancel();
    }

    private void Card_MouseLeftButtonDown(object sender, MouseButtonEventArgs e)
    {
        if (e.ButtonState == MouseButtonState.Pressed && e.OriginalSource is not Button)
        {
            try { DragMove(); } catch { }
        }
    }

    private void CloseButton_Click(object sender, RoutedEventArgs e)
    {
        if (_busy)
        {
            _cts?.Cancel();
            return;
        }
        Close();
    }

    private void OpenGitHub_Click(object sender, RoutedEventArgs e)
    {
        Process.Start(new ProcessStartInfo(Updater.ReleasesPageUrl) { UseShellExecute = true });
    }

    private async void RefreshButton_Click(object sender, RoutedEventArgs e)
    {
        if (_busy) return;
        await LoadReleasesAsync();
    }

    private void FilterChanged(object sender, RoutedEventArgs e)
    {
        if (!IsLoaded) return;
        RenderReleases();
    }

    private async Task LoadReleasesAsync()
    {
        SetBusy(true, "Fetching published GitHub releases…");
        ReleasesPanel.Children.Clear();
        ReleasesPanel.Children.Add(MakePlaceholder("Loading GitHub releases…"));

        _cts?.Cancel();
        _cts = new CancellationTokenSource();
        try
        {
            var (releases, error) = await Updater.ListReleasesAsync(_cts.Token);
            _allReleases = releases;
            if (releases.Count == 0)
            {
                ReleasesPanel.Children.Clear();
                ReleasesPanel.Children.Add(MakePlaceholder(error ?? "No downloadable GitHub releases found."));
                SetStatus("Could not load GitHub releases: " + (error ?? "empty list"), "#FB7185");
            }
            else
            {
                RenderReleases();
                SetStatus($"Loaded {releases.Count} GitHub release{(releases.Count == 1 ? "" : "s")}. Pick any version to switch or revert.", null);
            }
        }
        catch (OperationCanceledException)
        {
            SetStatus("Cancelled.", null);
        }
        catch (Exception ex)
        {
            ReleasesPanel.Children.Clear();
            ReleasesPanel.Children.Add(MakePlaceholder("Failed to load releases: " + ex.Message));
            SetStatus("Error loading releases: " + ex.Message, "#FB7185");
        }
        finally
        {
            SetBusy(false, null);
        }
    }

    private void RenderReleases()
    {
        ReleasesPanel.Children.Clear();
        var showPre = ShowPrereleasesCheck.IsChecked == true;
        var filtered = _allReleases.Where(r => showPre || !r.IsPrerelease).ToList();

        if (filtered.Count == 0)
        {
            ReleasesPanel.Children.Add(MakePlaceholder("No releases match the current filter."));
            return;
        }

        var latestStableTag = _allReleases.FirstOrDefault(r => !r.IsPrerelease)?.TagName;

        foreach (var rel in filtered)
        {
            var isInstalled = string.Equals(rel.TagName, _installedTag, StringComparison.OrdinalIgnoreCase);
            var isLatestStable = string.Equals(rel.TagName, latestStableTag, StringComparison.OrdinalIgnoreCase);
            ReleasesPanel.Children.Add(BuildReleaseCard(rel, isInstalled, isLatestStable));
        }
    }

    private Border BuildReleaseCard(ReleaseInfo rel, bool isInstalled, bool isLatestStable)
    {
        var card = new Border
        {
            Background = new SolidColorBrush((Color)ColorConverter.ConvertFromString(isInstalled ? "#162236" : "#141824")),
            BorderBrush = new SolidColorBrush((Color)ColorConverter.ConvertFromString(isInstalled ? "#2D4A73" : "#252D42")),
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(11),
            Padding = new Thickness(12, 9, 12, 9),
            Margin = new Thickness(0, 0, 0, 7),
        };

        var grid = new Grid();
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

        var left = new StackPanel { Margin = new Thickness(0, 0, 10, 0) };

        // Top row: Tag + pills
        var titleRow = new WrapPanel { Orientation = Orientation.Horizontal };
        titleRow.Children.Add(new TextBlock
        {
            Text = rel.TagName,
            FontSize = 14,
            FontWeight = FontWeights.Bold,
            Foreground = (Brush)FindResource("TextPrimary"),
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 8, 0),
        });

        if (isInstalled)
            titleRow.Children.Add(MakeBadge("INSTALLED", "#14233A", "#2D4A73", "#93C5FD"));
        if (isLatestStable)
            titleRow.Children.Add(MakeBadge("LATEST STABLE", "#132A1F", "#1F5137", "#4ADE80"));
        if (rel.IsPrerelease)
            titleRow.Children.Add(MakeBadge("PRE-RELEASE", "#221738", "#5B3A8C", "#D8B4FE"));

        left.Children.Add(titleRow);

        // Metadata line: date • size • title
        var metaParts = new List<string>();
        if (rel.PublishedAt is DateTimeOffset dt)
            metaParts.Add(dt.ToLocalTime().ToString("MMM d, yyyy"));
        if (rel.UpdateZip is { Size: > 0 } zip)
            metaParts.Add($"{zip.Size / (1024.0 * 1024.0):0.0} MB");
        else if (rel.LarpExe is { Size: > 0 } larp)
            metaParts.Add($"{larp.Size / (1024.0 * 1024.0):0.0} MB");
        if (!string.IsNullOrWhiteSpace(rel.Title) &&
            !rel.Title.Equals(rel.TagName, StringComparison.OrdinalIgnoreCase))
        {
            metaParts.Add(rel.Title);
        }

        left.Children.Add(new TextBlock
        {
            Text = string.Join("  •  ", metaParts),
            FontSize = 11,
            Foreground = (Brush)FindResource("TextMuted"),
            TextTrimming = TextTrimming.CharacterEllipsis,
            Margin = new Thickness(0, 3, 0, 0),
        });

        Grid.SetColumn(left, 0);
        grid.Children.Add(left);

        // Action button
        string actionLabel;
        if (isInstalled)
            actionLabel = "Reinstall";
        else if (rel.ParsedVersion < _installedVersion)
            actionLabel = "Revert";
        else
            actionLabel = "Install";

        var btn = new Button
        {
            Content = actionLabel,
            Padding = new Thickness(13, 6, 13, 6),
            FontSize = 12,
            VerticalAlignment = VerticalAlignment.Center,
            Style = (Style)FindResource(actionLabel == "Revert" ? "PrimaryButton" : "SecondaryButton"),
            ToolTip = $"Download, SHA-256 verify, and switch this install to {rel.TagName}",
        };
        btn.Click += async (_, _) => await InstallSelectedAsync(rel, actionLabel);
        Grid.SetColumn(btn, 1);
        grid.Children.Add(btn);

        card.Child = grid;
        return card;
    }

    private static Border MakeBadge(string text, string bg, string border, string fg) =>
        new()
        {
            Background = new SolidColorBrush((Color)ColorConverter.ConvertFromString(bg)),
            BorderBrush = new SolidColorBrush((Color)ColorConverter.ConvertFromString(border)),
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(8),
            Padding = new Thickness(6, 1.5, 6, 1.5),
            Margin = new Thickness(0, 0, 5, 0),
            VerticalAlignment = VerticalAlignment.Center,
            Child = new TextBlock
            {
                Text = text,
                FontSize = 9.5,
                FontWeight = FontWeights.Bold,
                Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString(fg)),
            },
        };

    private TextBlock MakePlaceholder(string message) =>
        new()
        {
            Text = message,
            FontSize = 12,
            Foreground = (Brush)FindResource("TextMuted"),
            HorizontalAlignment = HorizontalAlignment.Center,
            Margin = new Thickness(12, 48, 12, 48),
            TextWrapping = TextWrapping.Wrap,
        };

    private async Task InstallSelectedAsync(ReleaseInfo release, string verb)
    {
        if (_busy) return;

        if (Process.GetProcessesByName("larp").Length > 0 ||
            Process.GetProcessesByName("game_scarlett_master").Length > 0)
        {
            MessageBox.Show(
                this,
                "Please close GTA VI / larp.exe before switching versions.",
                "KittyGasm-More Orgasmic Version Switcher",
                MessageBoxButton.OK,
                MessageBoxImage.Warning);
            return;
        }

        var keepLauncher = KeepLauncherCheck.IsChecked == true;
        var sizeNote = release.UpdateZip is { Size: > 0 } z
            ? $" ({z.Size / (1024.0 * 1024.0):0.0} MB)"
            : "";
        var launcherNote = keepLauncher
            ? "This launcher will be kept so you can switch versions again anytime."
            : "This will also replace CnfLauncher.exe with that release's launcher.";

        var confirm = MessageBox.Show(
            this,
            $"{verb} KittyGasm-More Orgasmic to {release.TagName}{sizeNote}?\n" +
            $"(Currently installed: {_installedTag})\n\n" +
            $"{launcherNote}\n" +
            "Your game files, saves, settings, and shader cache will not be modified.",
            "KittyGasm-More Orgasmic Version Switcher",
            MessageBoxButton.YesNo,
            MessageBoxImage.Question);
        if (confirm != MessageBoxResult.Yes) return;

        _cts?.Cancel();
        _cts = new CancellationTokenSource();
        SetBusy(true, $"Preparing {release.TagName}…");
        try
        {
            var progress = new Progress<string>(msg => SetStatus(msg, "#FDE047"));
            await Updater.DownloadAndStageUpdateAsync(release, _cnfRoot, progress, _cts.Token, keepLauncher);
            AppliedVersionSwitch = true;
            Close();
        }
        catch (OperationCanceledException)
        {
            SetStatus("Version switch cancelled.", null);
        }
        catch (Exception ex)
        {
            SetStatus("Switch failed: " + ex.Message, "#FB7185");
            var open = MessageBox.Show(
                this,
                $"Could not switch to {release.TagName}:\n{ex.Message}\n\nOpen this release on GitHub in your browser?",
                "KittyGasm-More Orgasmic Version Switcher",
                MessageBoxButton.YesNo,
                MessageBoxImage.Error);
            if (open == MessageBoxResult.Yes)
            {
                Process.Start(new ProcessStartInfo(release.HtmlUrl) { UseShellExecute = true });
            }
        }
        finally
        {
            SetBusy(false, null);
        }
    }

    private void SetBusy(bool busy, string? status)
    {
        _busy = busy;
        RefreshButton.IsEnabled = !busy;
        ShowPrereleasesCheck.IsEnabled = !busy;
        KeepLauncherCheck.IsEnabled = !busy;
        ReleasesPanel.IsEnabled = !busy;
        CloseButton.Content = busy ? "Cancel" : "Close";
        if (status != null) SetStatus(status, "#FDE047");
    }

    private void SetStatus(string message, string? hexColor)
    {
        StatusText.Text = message;
        StatusText.Foreground = hexColor == null
            ? (Brush)FindResource("TextMuted")
            : new SolidColorBrush((Color)ColorConverter.ConvertFromString(hexColor));
    }
}
