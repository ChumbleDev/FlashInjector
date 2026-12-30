// The app inside test/silverlight.xap. Build it with make_silverlight_xap.py.
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;

public class App : Application
{
    public App()
    {
        Startup += delegate
        {
            var white = new SolidColorBrush(Colors.White);
            var text = new TextBlock { Text = "XAP app running", FontSize = 24, Foreground = white };
            var button = new Button { Content = "Click me", Width = 200, Height = 60, Margin = new Thickness(20) };
            button.Click += delegate { text.Text = "Button clicked"; };
            var panel = new StackPanel { Background = new SolidColorBrush(Color.FromArgb(255, 32, 32, 96)) };
            panel.Children.Add(button);
            panel.Children.Add(text);
            RootVisual = panel;
        };
    }
}
