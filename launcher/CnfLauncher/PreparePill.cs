using System.IO;
using System.Text;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;

namespace CnfLauncher;

/// <summary>
/// The pill Play shows while <c>launch.ps1 -Prepare</c> runs <c>larp prepare</c>: every shader of the
/// game translated and its pipeline compiled before the game starts, with the threads the MAX BLAST
/// slider gives. It reads the progress larp writes to logs\prepare.log
/// (<c>PROGRESS &lt;per mille&gt; &lt;shaders&gt; &lt;pipelines&gt;</c>). The pill only shows progress: there is
/// no Skip, the game starts when the preparation ends, and Play never fails because of it.
/// </summary>
internal sealed class PreparePill : Window
{
    private static readonly Brush Orange = Freeze(new SolidColorBrush(Color.FromRgb(0xF9, 0x73, 0x16)));
    private static readonly Brush Muted = Freeze(new SolidColorBrush(Color.FromRgb(0x94, 0xA3, 0xB8)));

    private readonly TextBlock _title;
    private readonly TextBlock _detail;
    private readonly Border _fill;
    private readonly Border _track;
    private readonly string _threads;
    private double _fraction;

    public PreparePill(Window owner, string threads)
    {
        _threads = threads;
        Owner = owner;
        WindowStyle = WindowStyle.None;
        AllowsTransparency = true;
        Background = Brushes.Transparent;
        ResizeMode = ResizeMode.NoResize;
        ShowInTaskbar = false;
        SizeToContent = SizeToContent.Height;
        Width = 460;
        WindowStartupLocation = WindowStartupLocation.CenterOwner;
        FontFamily = new FontFamily("Segoe UI");

        _title = new TextBlock
        {
            Text = "Preparing shaders…",
            Foreground = Brushes.White,
            FontSize = 15,
            FontWeight = FontWeights.SemiBold,
        };
        _detail = new TextBlock
        {
            Text = $"Starting · {_threads}",
            Foreground = Muted,
            FontSize = 12,
            Margin = new Thickness(0, 2, 0, 0),
        };
        _fill = new Border { Background = Orange, CornerRadius = new CornerRadius(4), HorizontalAlignment = HorizontalAlignment.Left, Width = 0 };
        _track = new Border
        {
            Background = new SolidColorBrush(Color.FromRgb(0x28, 0x18, 0x12)),
            CornerRadius = new CornerRadius(4),
            Height = 8,
            Margin = new Thickness(0, 10, 0, 0),
            Child = _fill,
        };
        _track.SizeChanged += (_, _) => Layout();

        var text = new StackPanel();
        text.Children.Add(_title);
        text.Children.Add(_detail);
        text.Children.Add(_track);

        Content = new Border
        {
            Background = new SolidColorBrush(Color.FromRgb(0x13, 0x1B, 0x2A)),
            BorderBrush = Orange,
            BorderThickness = new Thickness(1.5),
            CornerRadius = new CornerRadius(28),
            Padding = new Thickness(26, 14, 26, 16),
            Child = text,
        };
        MouseLeftButtonDown += (_, e) =>
        {
            if (e.ButtonState == MouseButtonState.Pressed) DragMove();
        };
    }

    /// <summary>Shows the latest progress line of <paramref name="log"/>, if there is one.</summary>
    public void ShowProgressFrom(string log)
    {
        var line = LastProgressLine(log);
        if (line == null) return;
        var parts = line.Split(' ', StringSplitOptions.RemoveEmptyEntries);
        if (parts.Length < 4
            || !int.TryParse(parts[1], out var perMille)
            || !long.TryParse(parts[2], out var shaders)
            || !long.TryParse(parts[3], out var pipelines))
        {
            return;
        }
        _fraction = Math.Clamp(perMille / 1000.0, 0, 1);
        _title.Text = perMille >= 1000 ? "Shaders ready — starting GTA VI…" : $"Preparing shaders… {perMille / 10}%";
        _detail.Text = $"{shaders:N0} shaders · {pipelines:N0} pipelines · {_threads}";
        Layout();
    }

    private void Layout() => _fill.Width = Math.Max(0, _track.ActualWidth * _fraction);

    /// <summary>The last <c>PROGRESS</c> line of the log larp is still writing, read without locking it.</summary>
    internal static string? LastProgressLine(string log)
    {
        try
        {
            using var stream = new FileStream(log, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            var take = (int)Math.Min(stream.Length, 8192);
            stream.Seek(-take, SeekOrigin.End);
            var buffer = new byte[take];
            var read = stream.Read(buffer, 0, take);
            var lines = Encoding.UTF8.GetString(buffer, 0, read).Split('\n');
            for (var i = lines.Length - 1; i >= 0; i--)
            {
                var l = lines[i].Trim();
                if (l.StartsWith("PROGRESS ", StringComparison.Ordinal)) return l;
            }
        }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
        return null;
    }

    private static Brush Freeze(SolidColorBrush b)
    {
        b.Freeze();
        return b;
    }
}
