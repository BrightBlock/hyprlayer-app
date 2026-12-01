using System; using System.Diagnostics; using System.IO; using System.Runtime.InteropServices; using System.Text; using System.Threading;
// Windowless (winexe) in-session helper. Reads cmd.txt beside it: `idle`, `start <exe> <args> [KEY=VALUE...]`
// or `close <pid>`; writes out.txt, then done.txt. `start` prints the env it guards and refuses one that leaves the run dir.
static class P {
  [StructLayout(LayoutKind.Sequential)] struct LI { public uint cb; public uint t; }
  [DllImport("user32.dll")] static extern bool GetLastInputInfo(ref LI p);
  [DllImport("kernel32.dll")] static extern uint GetTickCount();
  [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  static uint Idle() { var l = new LI(); l.cb = (uint)Marshal.SizeOf(l); GetLastInputInfo(ref l); return GetTickCount() - l.t; }
  static string Fg() { uint pid; GetWindowThreadProcessId(GetForegroundWindow(), out pid); string n = "?"; try { n = Process.GetProcessById((int)pid).ProcessName; } catch {} return pid + " " + n; }
  // Each var and its dir under run. codex and OpenCode resolve home through the known folder, so they need CODEX_HOME and XDG_*.
  static readonly string[,] Env = {
    { "HOME", "home" }, { "USERPROFILE", "home" }, { "APPDATA", "appdata" }, { "LOCALAPPDATA", "localappdata" },
    { "TEMP", "tmp" }, { "TMP", "tmp" }, { "CLAUDE_CONFIG_DIR", "claude" }, { "CODEX_HOME", "home\\.codex" },
    { "XDG_CONFIG_HOME", "home\\.config" }, { "XDG_DATA_HOME", "home\\.local\\share" }, { "XDG_STATE_HOME", "home\\.local\\state" }, { "XDG_CACHE_HOME", "home\\.cache" },
    { "HYPRLAYER_APP_CONFIG_DIR", "srv\\config" }, { "HYPRLAYER_APP_DATA_DIR", "srv\\data" }, { "HYPRLAYER_APP_LOG_DIR", "srv\\logs" } };
  static int Main() {
    string dir = AppDomain.CurrentDomain.BaseDirectory.TrimEnd('\\'); string R = dir + "\\run";
    string[] c = File.ReadAllLines(dir + "\\cmd.txt"); var o = new StringBuilder();
    try {
      o.AppendLine(DateTime.Now.ToString("o") + " session " + Process.GetCurrentProcess().SessionId + " cmd " + c[0]);
      if (c[0] == "idle") { for (int i = 1; i <= 6; i++) { o.AppendLine("sample " + i + " idle_ms " + Idle() + " fg " + Fg()); if (i < 6) Thread.Sleep(2000); } }
      else if (c[0] == "start") {
        var si = new ProcessStartInfo(c[1], c[2]); si.UseShellExecute = false; si.CreateNoWindow = true; si.WorkingDirectory = R;
        var e = si.EnvironmentVariables;
        for (int i = 0; i < Env.GetLength(0); i++) e[Env[i, 0]] = R + "\\" + Env[i, 1];
        for (int i = 3; i < c.Length; i++) { int k = c[i].IndexOf('='); if (k > 0) e[c[i].Substring(0, k)] = c[i].Substring(k + 1); }
        string bad = "";
        // The CLI config resolves through USERPROFILE's AppData\Roaming, not APPDATA; without it the server falls back to cwd.
        string[] need = { "AppData\\Roaming", "AppData\\Local" };
        for (int i = 0; i < Env.GetLength(0); i++) {
          string v = Env[i, 0], p = string.IsNullOrEmpty(e[v]) ? "" : Path.GetFullPath(e[v]);
          o.AppendLine("env " + v + "=" + p);
          if (!p.StartsWith(R + "\\", StringComparison.OrdinalIgnoreCase)) bad += " " + v + " is outside " + R + ";";
          else if (!Directory.Exists(p)) bad += " " + v + " dir is missing;";
        }
        foreach (var n in need) if (!Directory.Exists(Path.Combine(e["USERPROFILE"], n))) bad += " USERPROFILE\\" + n + " is missing;";
        if (bad != "") throw new Exception("REFUSED" + bad);
        var pr = Process.Start(si); o.AppendLine("pid " + pr.Id);
      }
      else if (c[0] == "close") { var p = Process.GetProcessById(int.Parse(c[1])); o.AppendLine("closed " + p.CloseMainWindow()); }
      o.AppendLine("idle_ms " + Idle() + " fg " + Fg());
    } catch (Exception x) { o.AppendLine("ERROR " + x.Message); }
    File.WriteAllText(dir + "\\out.txt", o.ToString()); File.WriteAllText(dir + "\\done.txt", "done"); return 0;
  }
}
