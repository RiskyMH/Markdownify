using Microsoft.UI.Xaml;

namespace Markdownify;

public partial class App : Application
{
    private Window? _window;

    // Startup log is append-only across launches: rotate at this size.
    private const long MaxStartupLogBytes = 1_000_000;

    // Startup stage log (LocalAppData\Markdownify\startup.log): lets a
    // field diagnosis pinpoint bootstrap/XAML/window failures from the
    // log alone. Best-effort; never throws.
    internal static void StartupLog(string stage)
    {
        try
        {
            var dir = System.IO.Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                "Markdownify");
            System.IO.Directory.CreateDirectory(dir);
            var path = System.IO.Path.Combine(dir, "startup.log");
            // The log is append-only across launches: rotate one
            // generation at 1 MB instead of growing forever.
            try
            {
                var info = new System.IO.FileInfo(path);
                if (info.Exists && info.Length > MaxStartupLogBytes)
                    System.IO.File.Move(path, path + ".1", overwrite: true);
            }
            catch (Exception)
            {
                // Rotation is best-effort; keep appending below.
            }
            System.IO.File.AppendAllText(path, $"{DateTime.Now:O} {stage}\n");
        }
        catch (Exception)
        {
            // Logging must never crash startup.
        }
    }

    public App()
    {
        StartupLog("App.ctor enter");
        InitializeComponent();
        StartupLog("App.ctor after InitializeComponent");
        UnhandledException += (_, e) =>
        {
            StartupLog($"UnhandledException: {e.Exception}");
            e.Handled = false;
        };
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        StartupLog("OnLaunched enter");
        _window = new MainWindow();
        StartupLog("MainWindow created");
        _window.Activate();
        StartupLog("MainWindow activated");
    }
}
