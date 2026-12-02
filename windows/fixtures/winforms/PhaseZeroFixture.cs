using System.Diagnostics;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Windows.Forms;

public static class BackstagePhaseZeroFixture
{
    private static readonly Color Before = Color.FromArgb(234, 52, 185);
    private static readonly Color After = Color.FromArgb(36, 199, 143);

    [DllImport("user32.dll")]
    private static extern bool SetProcessDPIAware();

    public static void Run(string runId, int ownerProcessId)
    {
        SetProcessDPIAware();

        using (var owner = Process.GetProcessById(ownerProcessId))
        using (var form = new Form())
        using (var timer = new Timer())
        {
            // Keep observing this specific process even if Windows reuses its PID.
            owner.EnableRaisingEvents = true;
            var lifetime = Stopwatch.StartNew();
            timer.Interval = 500;
            timer.Tick += delegate
            {
                if (owner.HasExited || lifetime.Elapsed.TotalMinutes >= 5)
                    form.Close();
            };

            form.Text = "Backstage fixture " + runId;
            form.StartPosition = FormStartPosition.CenterScreen;
            form.AutoScaleMode = AutoScaleMode.None;
            form.ClientSize = new Size(340, 322);

            var marker = new Panel { BackColor = Before, Bounds = new Rectangle(16, 16, 120, 64) };
            var counter = new Label { Text = "Count: 0", Bounds = new Rectangle(154, 18, 160, 22) };
            var increment = new Button { Text = "Increment", Bounds = new Rectangle(154, 44, 140, 26) };
            int count = 0;
            increment.Click += delegate
            {
                counter.Text = "Count: " + ++count;
                marker.BackColor = count % 2 == 0 ? Before : After;
            };

            var text = new TextBox { AccessibleName = "Fixture text", Bounds = new Rectangle(16, 96, 280, 24) };
            var password = new TextBox
            {
                AccessibleName = "Fixture password",
                UseSystemPasswordChar = true,
                Bounds = new Rectangle(16, 126, 280, 24)
            };
            var choices = new ListBox
            {
                AccessibleName = "Fixture choices",
                Bounds = new Rectangle(16, 157, 130, 58)
            };
            choices.Items.AddRange(new object[] { "First choice", "Alternative" });
            choices.SelectedIndex = 0;
            var check = new CheckBox { Text = "Fixture toggle", Bounds = new Rectangle(154, 155, 150, 25) };

            var menuResult = new Label { Text = "Menu idle", Bounds = new Rectangle(154, 185, 150, 24) };
            var menuAction = new ToolStripMenuItem("Run fixture action") { AccessibleName = "Run fixture action" };
            menuAction.Click += delegate { menuResult.Text = "Menu invoked"; };
            var fixtureMenu = new ToolStripMenuItem("Fixture menu") { AccessibleName = "Fixture menu" };
            fixtureMenu.DropDownItems.Add(menuAction);
            // Leave the original client coordinates available for the controls and pixel checks.
            var menu = new MenuStrip { Dock = DockStyle.Bottom };
            menu.Items.Add(fixtureMenu);
            form.MainMenuStrip = menu;

            var dialogButton = new Button { Text = "Open dialog", Bounds = new Rectangle(16, 235, 130, 28) };
            dialogButton.Click += delegate
            {
                form.BeginInvoke(new MethodInvoker(delegate
                {
                    using (Form dialog = AuxiliaryWindow("Fixture dialog " + runId))
                        dialog.ShowDialog(form);
                }));
            };
            var secondButton = new Button { Text = "Open second window", Bounds = new Rectangle(154, 235, 158, 28) };
            secondButton.Click += delegate
            {
                AuxiliaryWindow("Fixture second window " + runId).Show(form);
            };

            form.Controls.AddRange(new Control[]
            {
                marker, counter, increment, text, password, choices, check, menuResult, dialogButton, secondButton, menu
            });
            timer.Start();
            Application.Run(form);
        }
    }

    private static Form AuxiliaryWindow(string title)
    {
        var form = new Form
        {
            Text = title,
            StartPosition = FormStartPosition.CenterParent,
            ClientSize = new Size(220, 84),
            ShowInTaskbar = false
        };
        var close = new Button { Text = "Close fixture window", Bounds = new Rectangle(22, 22, 176, 30) };
        close.Click += delegate { form.Close(); };
        form.Controls.Add(close);
        form.CancelButton = close;
        return form;
    }
}
