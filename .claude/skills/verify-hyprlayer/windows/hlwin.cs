using System; using System.Diagnostics; using System.IO; using System.Runtime.InteropServices; using System.Text; using System.Threading;
// Windowless (winexe) in-session helper. Reads cmd.txt beside it: `idle`, `start <exe> <args> [KEY=VALUE...]`
// or `close <pid>`; writes out.txt, then done.txt. `start` refuses an env that leaves the run dir.
static class P {
  [StructLayout(LayoutKind.Sequential)] struct LI { public uint cb; public uint t; }
  [DllImport("user32.dll")] static extern bool GetLastInputInfo(ref LI p);
  [DllImport("kernel32.dll")] static extern uint GetTickCount();
  [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  static uint Idle() { var l = new LI(); l.cb = (uint)Marshal.SizeOf(l); GetLastInputInfo(ref l); return GetTickCount() - l.t; }
  static string Fg() { uint pid; GetWindowThreadProcessId(GetForegroundWindow(), out pid); string n = "?"; try { n = Process.GetProcessById((int)pid).ProcessName; } catch {} return pid + " " + n; }
  static int Main() {
    string dir = AppDomain.CurrentDomain.BaseDirectory.TrimEnd('\\'); string R = dir + "\\run";
    string[] c = File.ReadAllLines(dir + "\\cmd.txt"); var o = new StringBuilder();
    try {
      o.AppendLine(DateTime.Now.ToString("o") + " session " + Process.GetCurrentProcess().SessionId + " cmd " + c[0]);
      if (c[0] == "idle") { for (int i = 0; i < 6; i++) { o.AppendLine("idle_ms " + Idle() + " fg " + Fg()); Thread.Sleep(2000); } }
      else if (c[0] == "start") {
        var si = new ProcessStartInfo(c[1], c[2]); si.UseShellExecute = false; si.CreateNoWindow = true; si.WorkingDirectory = R;
        var e = si.EnvironmentVariables;
        e["HOME"] = R + "\\home"; e["USERPROFILE"] = R + "\\home"; e["APPDATA"] = R + "\\appdata"; e["LOCALAPPDATA"] = R + "\\localappdata";
        e["TEMP"] = R + "\\tmp"; e["TMP"] = R + "\\tmp";
        e["HYPRLAYER_APP_CONFIG_DIR"] = R + "\\srv\\config"; e["HYPRLAYER_APP_DATA_DIR"] = R + "\\srv\\data"; e["HYPRLAYER_APP_LOG_DIR"] = R + "\\srv\\logs";
        e["CLAUDE_CONFIG_DIR"] = R + "\\claude";
        for (int i = 3; i < c.Length; i++) { int k = c[i].IndexOf('='); if (k > 0) e[c[i].Substring(0, k)] = c[i].Substring(k + 1); }
        foreach (var v in new[] { "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "HYPRLAYER_APP_CONFIG_DIR", "HYPRLAYER_APP_DATA_DIR", "HYPRLAYER_APP_LOG_DIR", "CLAUDE_CONFIG_DIR" })
          if (string.IsNullOrEmpty(e[v]) || !Path.GetFullPath(e[v]).StartsWith(R + "\\", StringComparison.OrdinalIgnoreCase)) throw new Exception("REFUSED " + v + "=" + e[v] + " is outside " + R);
        var p = Process.Start(si); o.AppendLine("pid " + p.Id);
      }
      else if (c[0] == "close") { var p = Process.GetProcessById(int.Parse(c[1])); o.AppendLine("closed " + p.CloseMainWindow()); }
      o.AppendLine("idle_ms " + Idle() + " fg " + Fg());
    } catch (Exception x) { o.AppendLine("ERROR " + x.Message); }
    File.WriteAllText(dir + "\\out.txt", o.ToString()); File.WriteAllText(dir + "\\done.txt", "done"); return 0;
  }
}
