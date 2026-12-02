using System;
using System.IO;
using System.Media;
using System.Text;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;

namespace BackstageWpfFixture;

public partial class FixtureWindow : Window
{
    private static readonly SolidColorBrush Pink = MarkerBrush(0xEA, 0x34, 0xB9);
    private static readonly SolidColorBrush Green = MarkerBrush(0x24, 0xC7, 0x8F);
    private uint count;
    private Window? secondWindow;
    private SoundPlayer? tone;

    public FixtureWindow()
    {
        InitializeComponent();
    }

    private static SolidColorBrush MarkerBrush(byte red, byte green, byte blue)
    {
        var brush = new SolidColorBrush(Color.FromRgb(red, green, blue));
        brush.Freeze();
        return brush;
    }

    private void Increment(object sender, RoutedEventArgs args)
    {
        count++;
        CounterValue.Text = FormattableString.Invariant($"Counter: {count}");
        Marker.Background = count % 2 == 0 ? Pink : Green;
    }

    private Window CreateAuxiliaryWindow(string title, bool modal)
    {
        var panel = new StackPanel { Margin = new Thickness(16) };
        panel.Children.Add(new Border
        {
            Background = Pink,
            Width = 120,
            Height = 56,
            HorizontalAlignment = HorizontalAlignment.Left
        });

        var window = new Window
        {
            Title = title,
            Owner = this,
            Width = 250,
            SizeToContent = SizeToContent.Height,
            ResizeMode = ResizeMode.NoResize,
            WindowStartupLocation = WindowStartupLocation.CenterOwner,
            ShowInTaskbar = false,
            ShowActivated = modal,
            Content = panel
        };

        if (modal)
        {
            var ok = new Button
            {
                Content = "OK",
                Width = 96,
                Height = 26,
                Margin = new Thickness(0, 12, 0, 0),
                HorizontalAlignment = HorizontalAlignment.Left,
                IsDefault = true,
                IsCancel = true
            };
            ok.Click += (_, _) => window.DialogResult = true;
            panel.Children.Add(ok);
        }
        return window;
    }

    private void OpenDialog(object sender, RoutedEventArgs args)
    {
        CreateAuxiliaryWindow("Fixture Dialog", modal: true).ShowDialog();
    }

    private void OpenSecondWindow(object sender, RoutedEventArgs args)
    {
        if (secondWindow is null)
        {
            secondWindow = CreateAuxiliaryWindow("Second Window", modal: false);
            secondWindow.Closed += (_, _) => secondWindow = null;
            secondWindow.Show();
        }
    }

    private void PlayTone(object sender, RoutedEventArgs args)
    {
        tone ??= CreateTone();
        tone.Play();
    }

    private static SoundPlayer CreateTone()
    {
        const int sampleRate = 16000;
        const int frames = sampleRate / 5;
        const int pcmBytes = frames * sizeof(short);
        var stream = new MemoryStream(44 + pcmBytes);
        using (var writer = new BinaryWriter(stream, Encoding.ASCII, leaveOpen: true))
        {
            writer.Write("RIFF"u8);
            writer.Write(36 + pcmBytes);
            writer.Write("WAVEfmt "u8);
            writer.Write(16);
            writer.Write((short)1); // PCM
            writer.Write((short)1); // Mono
            writer.Write(sampleRate);
            writer.Write(sampleRate * sizeof(short));
            writer.Write((short)sizeof(short));
            writer.Write((short)16);
            writer.Write("data"u8);
            writer.Write(pcmBytes);
            for (var i = 0; i < frames; i++)
            {
                var phase = 2 * Math.PI * 440 * i / sampleRate;
                writer.Write((short)(3276 * Math.Sin(phase)));
            }
        }
        stream.Position = 0;
        var player = new SoundPlayer(stream);
        player.Load();
        return player;
    }

    protected override void OnClosed(EventArgs args)
    {
        tone?.Stop();
        tone?.Stream?.Dispose();
        tone?.Dispose();
        base.OnClosed(args);
    }
}
