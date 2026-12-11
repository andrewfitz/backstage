using System.Runtime.InteropServices;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;

namespace Backstage.WinUIFixture;

public sealed partial class MainWindow : Window
{
    private readonly SolidColorBrush _firstMarker = new(Windows.UI.Color.FromArgb(255, 234, 52, 185));
    private readonly SolidColorBrush _secondMarker = new(Windows.UI.Color.FromArgb(255, 36, 199, 143));
    private int _count;
    private Window? _secondWindow;

    public MainWindow()
    {
        InitializeComponent();
        AppWindow.Resize(new Windows.Graphics.SizeInt32(720, 720));
        Closed += (_, _) => _secondWindow?.Close();
    }

    private void Increment(object sender, RoutedEventArgs args)
    {
        _count++;
        Counter.Text = $"Counter: {_count}";
        Marker.Fill = _count % 2 == 0 ? _firstMarker : _secondMarker;
        FrameworkElementAutomationPeer.FromElement(Counter)?.RaiseAutomationEvent(AutomationEvents.LiveRegionChanged);
    }

    private async void OpenDialog(object sender, RoutedEventArgs args)
    {
        var dialog = new ContentDialog
        {
            Title = "Fixture Dialog",
            Content = "Backstage fixture dialog",
            CloseButtonText = "Close",
            XamlRoot = ((FrameworkElement)Content).XamlRoot,
        };
        AutomationProperties.SetName(dialog, "Fixture Dialog");
        await dialog.ShowAsync();
    }

    private void OpenSecondWindow(object sender, RoutedEventArgs args)
    {
        if (_secondWindow is null)
        {
            _secondWindow = new Window
            {
                Title = "Second Window",
                Content = new TextBlock
                {
                    Text = "Second Window",
                    Margin = new Thickness(20),
                },
            };
            _secondWindow.AppWindow.Resize(new Windows.Graphics.SizeInt32(420, 240));
            _secondWindow.Closed += (_, _) => _secondWindow = null;
        }

        _secondWindow.Activate();
    }

    private void PlayTone(object sender, RoutedEventArgs args)
    {
        const uint asynchronous = 0x0001;
        const uint noDefault = 0x0002;
        const uint noStop = 0x0010;
        const uint fileName = 0x00020000;
        PlaySound(Path.Combine(AppContext.BaseDirectory, "Assets", "Tone.wav"), IntPtr.Zero,
            asynchronous | noDefault | noStop | fileName);
    }

    [DllImport("winmm.dll", EntryPoint = "PlaySoundW", CharSet = CharSet.Unicode, ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool PlaySound(string sound, IntPtr module, uint flags);
}
