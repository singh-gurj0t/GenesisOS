// A small window made with Windows Forms, to see that .NET programs' windows
// work on Genesis OS: a text box, a button that greets what's typed there
// (and counts), a list and a check box. It also writes what happens to
// window.log beside it, with the milliseconds since its process started.
//
//   csc /nologo /platform:x64 /optimize+ /target:winexe /out:window64.exe window.cs
using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Windows.Forms;

class Greeter : Form
{
    readonly TextBox name = new TextBox();
    readonly Button greet = new Button();
    readonly Label answer = new Label();
    readonly CheckBox loud = new CheckBox();
    readonly ListBox past = new ListBox();
    int count;

    static void Log(string what)
    {
        int ms = (int)(DateTime.Now - Process.GetCurrentProcess().StartTime).TotalMilliseconds;
        string line = ms + " ms: " + what;
        Console.WriteLine(line);
        File.AppendAllText(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "window.log"), line + "\r\n");
    }

    Greeter()
    {
        Text = "A .NET window";
        ClientSize = new Size(420, 260);
        Label ask = new Label { Text = "Your name:", Location = new Point(16, 20), AutoSize = true };
        name.SetBounds(110, 16, 180, 24);
        greet.SetBounds(304, 14, 100, 28);
        greet.Text = "&Greet";
        loud.SetBounds(110, 48, 180, 24);
        loud.Text = "Loudly";
        answer.SetBounds(16, 80, 388, 28);
        answer.Font = new Font(FontFamily.GenericSansSerif, 14);
        past.SetBounds(16, 116, 388, 130);
        past.Anchor = AnchorStyles.Top | AnchorStyles.Bottom | AnchorStyles.Left | AnchorStyles.Right;
        AcceptButton = greet;
        Controls.AddRange(new Control[] { ask, name, greet, loud, answer, past });
        greet.Click += delegate
        {
            count++;
            string words = "Hello, " + name.Text + "!";
            answer.Text = loud.Checked ? words.ToUpper() : words;
            past.Items.Add(count + ": " + answer.Text);
            Log("greeted: " + answer.Text);
        };
        Shown += delegate { Log("shown, " + Process.GetCurrentProcess().WorkingSet64 / 1048576 + " MiB in use"); };
        FormClosed += delegate { Log("closed after " + count + " greetings"); };
    }

    [STAThread]
    static void Main()
    {
        Log("started");
        Application.EnableVisualStyles();
        Application.Run(new Greeter());
    }
}
