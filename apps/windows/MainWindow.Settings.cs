using System.Reflection;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media.Animation;
using Windows.Storage;
using MsApplicationData = Microsoft.Windows.Storage.ApplicationData;
using MsApplicationDataContainer = Microsoft.Windows.Storage.ApplicationDataContainer;
using System.Runtime.CompilerServices;

namespace Markdownify;

public sealed partial class MainWindow : Window
{
    // Native settings provider (Microsoft.Windows.Storage) for an
    // unpackaged app. GetDefault() requires package identity and throws
    // here, so the supported entry point is GetForUnpackaged(publisher,
    // product). It maps LocalSettings to
    // HKCU\SOFTWARE\Classes\Local Settings\Software\RiskyMH\Markdownify
    // and LocalPath to %LOCALAPPDATA%\RiskyMH\Markdownify. Callers
    // only write bool/string values. Initialization failure is logged and
    // rethrown (no silent fallback); Lazy<T> is thread-safe, so concurrent
    // first uses cannot initialize the native settings twice.
    private static readonly Lazy<MsApplicationData> NativeDataLazy = new(() =>
    {
        App.StartupLog("NativeSettings GetForUnpackaged enter");
        try
        {
            var data = MsApplicationData.GetForUnpackaged("RiskyMH", "Markdownify");
            App.StartupLog($"NativeSettings GetForUnpackaged ok LocalPath={data.LocalPath} TemporaryPath={data.TemporaryPath}");
            return data;
        }
        catch (Exception ex)
        {
            App.StartupLog($"NativeSettings GetForUnpackaged FAILED: {ex}");
            throw;
        }
    });

    private static MsApplicationData NativeData => NativeDataLazy.Value;

    private static readonly Lazy<MsApplicationDataContainer> LocalSettingsLazy =
        new(() => NativeData.LocalSettings);

    private static MsApplicationDataContainer LocalSettingsContainer => LocalSettingsLazy.Value;

    private static string? GetSettingString(string key) =>
        LocalSettingsContainer.Values.TryGetValue(key, out var v) ? v as string : null;

    private static bool GetSettingBool(string key, bool def) =>
        LocalSettingsContainer.Values.TryGetValue(key, out var v) && v is bool b ? b : def;

    private static void SetSetting(string key, object value) =>
        LocalSettingsContainer.Values[key] = value;

    private bool ReflowByDefault => GetSettingBool("reflowByDefault", false);

    private static void SelectRadioByTag(RadioButtons radios, string? tag)
    {
        foreach (var item in radios.Items)
        {
            if (item is RadioButton rb && (rb.Tag as string) == tag)
            {
                radios.SelectedItem = rb;
                return;
            }
        }
        if (radios.Items.Count > 0) radios.SelectedIndex = 0;
    }

    private static string? RadioTag(RadioButtons radios) =>
        (radios.SelectedItem as RadioButton)?.Tag as string;

    /// Loads persisted settings into the settings overlay controls and applies
    /// them all to the core (categories, enrichments, engines).
    private void LoadAndApplySettings()
    {
        // Engine availability comes from the core; when it cannot be
        // queried, keep every option enabled.
        var caps = ReadCapabilities();
        var hasOcr = caps?.HasOcr ?? true;
        var hasSpeech = caps?.HasSpeech ?? true;
        var hasMediaMetadata = caps?.HasMediaMetadata ?? true;
        var canOcrPdf = hasOcr && (caps?.HasPdfRenderer ?? true);

        _syncingSettings = true;
        try
        {
            // Stored preferences are kept as-is; only the effective
            // selection is derived so the UI never offers an engine the
            // core cannot run (no stored default is rewritten here).
            var pdfEngine = GetSettingString("pdfEngine") ?? "pdfkit";
            if (!canOcrPdf) pdfEngine = "text";
            SelectRadioByTag(PdfRadio, pdfEngine);

            var videoEngine = GetSettingString("videoEngine") ?? "captions";
            if (!hasSpeech) videoEngine = "captions";
            SelectRadioByTag(VideoRadio, videoEngine);

            SelectRadioByTag(DetectRadio, GetSettingString("detectMode") ?? "auto");
            EnrichPdfToggle.IsOn = hasOcr && GetSettingBool("enrichPDF", true);
            EnrichOfficeToggle.IsOn = hasOcr && GetSettingBool("enrichOffice", true);
            EnrichPdfMetaToggle.IsOn = GetSettingBool("enrichPDFMeta", true);
            EnrichMediaToggle.IsOn = hasMediaMetadata && GetSettingBool("enrichMedia", true);
            ReflowDefaultToggle.IsOn = GetSettingBool("reflowByDefault", false);
            CatDocumentToggle.IsOn = GetSettingBool("cat_document", GetSettingBool("catDocument", true));
            CatImageToggle.IsOn = hasOcr && GetSettingBool("cat_image", GetSettingBool("catImage", true));
            CatAudioToggle.IsOn = hasSpeech && GetSettingBool("cat_audio", GetSettingBool("catAudio", true));
            CatArchiveToggle.IsOn = GetSettingBool("cat_archive", GetSettingBool("catArchive", true));
            CatTextToggle.IsOn = GetSettingBool("cat_text", GetSettingBool("catText", true));
            CatDataToggle.IsOn = GetSettingBool("cat_data", GetSettingBool("catData", true));

            CatImageToggle.IsEnabled = hasOcr;
            EnrichPdfToggle.IsEnabled = hasOcr;
            EnrichOfficeToggle.IsEnabled = hasOcr;
            EnrichMediaToggle.IsEnabled = hasMediaMetadata;
            CatAudioToggle.IsEnabled = hasSpeech;
            // Exactly one option available: hide the other one rather than
            // leaving a disabled row. Zero options keep the unavailable row.
            SetRadioVisible(PdfRadio, "pdfkit", canOcrPdf);
            SetRadioVisible(VideoRadio, "transcribe", hasSpeech);
        }
        finally { _syncingSettings = false; }
        UpdateSettingsSummaries();
        ApplyAllSettingsToCore();
    }

    private static CoreBridge.CoreCapabilities? ReadCapabilities()
    {
        try { return CoreBridge.Capabilities(); }
        catch (Exception) { return null; }
    }

    private static void SetRadioVisible(RadioButtons radios, string tag, bool visible)
    {
        foreach (var item in radios.Items)
        {
            if (item is RadioButton rb && (rb.Tag as string) == tag)
            {
                rb.Visibility = visible ? Visibility.Visible : Visibility.Collapsed;
                return;
            }
        }
    }

    private void ApplyAllSettingsToCore()
    {
        try
        {
            CoreBridge.SetSpeechEngine(GetSettingString("speechEngine") ?? "auto");
            CoreBridge.SetParserEngine("richtext", GetSettingString("richTextEngine") ?? "rust");
            // Engines applied from the (capability-filtered) selection,
            // not the raw stored value, so UI and core agree.
            CoreBridge.SetParserEngine("pdf", RadioTag(PdfRadio) ?? "pdfkit");
            CoreBridge.SetParserEngine("video", RadioTag(VideoRadio) ?? "captions");
            CoreBridge.SetParserEngine("detect", RadioTag(DetectRadio) ?? "auto");
            CoreBridge.SetParserEngine("unknown", GetSettingString("unknownEngine") ?? "preview");
            CoreBridge.SetCategoryEnabled("document", CatDocumentToggle.IsOn);
            CoreBridge.SetCategoryEnabled("image", CatImageToggle.IsOn);
            CoreBridge.SetCategoryEnabled("audio", CatAudioToggle.IsOn);
            CoreBridge.SetCategoryEnabled("archive", CatArchiveToggle.IsOn);
            CoreBridge.SetCategoryEnabled("text", CatTextToggle.IsOn);
            CoreBridge.SetCategoryEnabled("data", CatDataToggle.IsOn);
            CoreBridge.SetFormatEnrichment("pdf", EnrichPdfToggle.IsOn);
            CoreBridge.SetFormatEnrichment("office", EnrichOfficeToggle.IsOn);
            CoreBridge.SetFormatEnrichment("pdfmeta", EnrichPdfMetaToggle.IsOn);
            CoreBridge.SetFormatEnrichment("media", EnrichMediaToggle.IsOn);
        }
        catch (Exception) { /* core dll unavailable: UI still works */ }
    }

    private void SettingsButton_Click(object sender, RoutedEventArgs e) =>
        ShowSettingsOverlay();

    private void ShowSettingsOverlay()
    {
        LoadAndApplySettings();
        AboutVersionText.Text = $"Markdownify {AppVersion()}";
        SettingsScrim.Visibility = Visibility.Visible;
        SettingsPanel.Visibility = Visibility.Visible;
        AnimateSettingsPanel(0);
    }

    /// <summary>
    /// Version shown in About: the assembly's informational version
    /// (composed VERSION+SHA from build-windows.ps1, or the VERSION base in
    /// Visual Studio), falling back to the core when the assembly has none.
    /// </summary>
    private static string AppVersion()
    {
        var informational = typeof(MainWindow).Assembly
            .GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion;
        if (!string.IsNullOrEmpty(informational)) return informational;
        try
        {
            var core = CoreBridge.Version();
            if (!string.IsNullOrEmpty(core)) return core;
        }
        catch (Exception) { /* core dll unavailable */ }
        return typeof(MainWindow).Assembly.GetName().Version?.ToString() ?? "unknown";
    }

    // The running slide animation, so a reopen can cancel a close that is
    // still sliding out (its Completed must then not collapse the overlay).
    private Storyboard? _settingsPanelStoryboard;

    private void HideSettingsOverlay() =>
        AnimateSettingsPanel(420, () =>
        {
            SettingsPanelTransform.X = 420;
            SettingsPanel.Visibility = Visibility.Collapsed;
            SettingsScrim.Visibility = Visibility.Collapsed;
        });

    /// <summary>
    /// Slides the panel to <paramref name="toX"/>; the optional
    /// <paramref name="completed"/> action runs only if this is still the
    /// current animation when it finishes.
    /// </summary>
    private void AnimateSettingsPanel(double toX, Action? completed = null)
    {
        var previous = _settingsPanelStoryboard;
        _settingsPanelStoryboard = null;
        previous?.Stop();
        var animation = new DoubleAnimation
        {
            To = toX,
            Duration = TimeSpan.FromMilliseconds(250),
        };
        Storyboard.SetTarget(animation, SettingsPanelTransform);
        Storyboard.SetTargetProperty(animation, "X");
        var storyboard = new Storyboard();
        storyboard.Children.Add(animation);
        storyboard.Completed += (_, _) =>
        {
            if (!ReferenceEquals(_settingsPanelStoryboard, storyboard)) return;
            _settingsPanelStoryboard = null;
            completed?.Invoke();
        };
        _settingsPanelStoryboard = storyboard;
        storyboard.Begin();
    }

    private void SettingsClose_Click(object sender, RoutedEventArgs e) => HideSettingsOverlay();

    private void SettingsScrim_Tapped(object sender, TappedRoutedEventArgs e) => HideSettingsOverlay();

    private static string RadioText(RadioButtons radios) =>
        (radios.SelectedItem as RadioButton)?.Content?.ToString() ?? "";

    private void UpdateSettingsSummaries()
    {
        EnginesSummary.Text =
            $"PDF: {RadioText(PdfRadio)} · Video: {RadioText(VideoRadio)} · Detection: {RadioText(DetectRadio)}";
        ReflowSummary.Text = ReflowDefaultToggle.IsOn ? "On for new files" : "Off for new files";
        var extractionOn = new[] { EnrichPdfToggle, EnrichOfficeToggle, EnrichPdfMetaToggle, EnrichMediaToggle }.Count(t => t.IsOn);
        ExtractionSummary.Text = $"{extractionOn} of 4 on";
        var formatsOn = new[] { CatDocumentToggle, CatImageToggle, CatAudioToggle, CatArchiveToggle, CatTextToggle, CatDataToggle }.Count(t => t.IsOn);
        FormatsSummary.Text = $"{formatsOn} of 6 on";
    }

    private void PdfRadio_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_syncingSettings || RadioTag(PdfRadio) is not { } tag) return;
        SetSetting("pdfEngine", tag);
        try { CoreBridge.SetParserEngine("pdf", tag); } catch (Exception) { }
        UpdateSettingsSummaries();
    }

    private void VideoRadio_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_syncingSettings || RadioTag(VideoRadio) is not { } tag) return;
        SetSetting("videoEngine", tag);
        try { CoreBridge.SetParserEngine("video", tag); } catch (Exception) { }
        UpdateSettingsSummaries();
    }

    private void DetectRadio_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_syncingSettings || RadioTag(DetectRadio) is not { } tag) return;
        SetSetting("detectMode", tag);
        try { CoreBridge.SetParserEngine("detect", tag); } catch (Exception) { }
        UpdateSettingsSummaries();
    }

    private enum ToggleCoreAction { None, Enrichment, Category }

    /// <summary>
    /// One table for every settings ToggleSwitch: the persisted key and
    /// the core setter it drives. Capability gating lives in
    /// LoadAndApplySettings (IsEnabled), not here.
    /// </summary>
    private static readonly (string Toggle, string SettingKey, string CoreKey, ToggleCoreAction Core)[] SettingsToggles =
    {
        ("ReflowDefaultToggle", "reflowByDefault", "", ToggleCoreAction.None),
        ("EnrichPdfToggle", "enrichPDF", "pdf", ToggleCoreAction.Enrichment),
        ("EnrichOfficeToggle", "enrichOffice", "office", ToggleCoreAction.Enrichment),
        ("EnrichPdfMetaToggle", "enrichPDFMeta", "pdfmeta", ToggleCoreAction.Enrichment),
        ("EnrichMediaToggle", "enrichMedia", "media", ToggleCoreAction.Enrichment),
        ("CatDocumentToggle", "cat_document", "document", ToggleCoreAction.Category),
        ("CatImageToggle", "cat_image", "image", ToggleCoreAction.Category),
        ("CatAudioToggle", "cat_audio", "audio", ToggleCoreAction.Category),
        ("CatArchiveToggle", "cat_archive", "archive", ToggleCoreAction.Category),
        ("CatTextToggle", "cat_text", "text", ToggleCoreAction.Category),
        ("CatDataToggle", "cat_data", "data", ToggleCoreAction.Category),
    };

    private void SettingsToggle_Toggled(object sender, RoutedEventArgs e)
    {
        if (_syncingSettings || sender is not ToggleSwitch toggle) return;
        foreach (var (name, settingKey, coreKey, core) in SettingsToggles)
        {
            if (toggle.Name != name) continue;
            SetSetting(settingKey, toggle.IsOn);
            try
            {
                if (core == ToggleCoreAction.Enrichment)
                    CoreBridge.SetFormatEnrichment(coreKey, toggle.IsOn);
                else if (core == ToggleCoreAction.Category)
                    CoreBridge.SetCategoryEnabled(coreKey, toggle.IsOn);
            }
            catch (Exception) { /* core dll unavailable: UI still works */ }
            break;
        }
        UpdateSettingsSummaries();
    }
}
