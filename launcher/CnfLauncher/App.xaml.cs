using System.Windows;

namespace CnfLauncher;

public partial class App : Application
{
    protected override void OnStartup(StartupEventArgs e)
    {
        base.OnStartup(e);
        var args = e.Args;

        // CnfLauncher.exe --verify-setup "<out.png>" ["<game folder>"]: render the setup popup and exit.
        var vs = Array.IndexOf(args, "--verify-setup");
        if (vs >= 0 && vs + 1 < args.Length)
        {
            GameSetupWindow.VerifyToPng(args[vs + 1], vs + 2 < args.Length ? args[vs + 2] : null);
            Shutdown();
            return;
        }

        // Ask for the game folder / executable before the launcher whenever they are missing or gone.
        // Automated checks (--verify-ui, --test-update, --test-hw) never stop for it.
        var automated = args.Any(a => a is "--verify-ui" or "--test-update" or "--test-hw");
        if (!automated)
        {
            var current = GameSetup.Load();
            if (!GameSetup.IsReady(current))
            {
                var setup = new GameSetupWindow(current, fromLauncher: false);
                if (setup.ShowDialog() != true)
                {
                    Shutdown();
                    return;
                }
            }
        }

        var main = new MainWindow();
        MainWindow = main;
        ShutdownMode = ShutdownMode.OnMainWindowClose;
        main.Show();
    }
}
