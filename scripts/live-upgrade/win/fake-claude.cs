// A claude stand-in whose turn takes long enough to update the app around it. Built on the test
// machine with the .NET Framework compiler; only the seeded profile's binary override points here.
// Stream-json (the composer) when asked for it, otherwise a terminal agent that runs its hooks.
using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;

static class FakeClaude {
  const int TurnSeconds = 150;
  static readonly JavaScriptSerializer Json = new JavaScriptSerializer();

  static void Log(string mode, string what) {
    File.AppendAllText(@"C:\hl-live\fake-claude.log",
      mode + " " + Process.GetCurrentProcess().Id + " " + DateTime.UtcNow.ToString("o") + " " + what + Environment.NewLine);
  }

  static int Main(string[] args) {
    if (args.Length > 0 && args[0] == "--version") { Console.WriteLine("2.1.334 (Claude Code)"); return 0; }
    string session = "", settings = "", output = "";
    bool stream = false, resume = false;
    for (int i = 0; i + 1 < args.Length; i++) {
      if (args[i] == "--session-id" || args[i] == "--resume") session = args[i + 1];
      if (args[i] == "--resume") resume = true;
      if (args[i] == "--settings") settings = args[i + 1];
      if (args[i] == "--input-format") stream = true;
      if (args[i] == "--output-format") output = args[i + 1];
    }
    if (output == "json") { Console.WriteLine("{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Live upgrade\"}"); return 0; }
    Console.OutputEncoding = new UTF8Encoding(false);
    if (stream) Composer(session); else Terminal(session, settings, resume);
    return 0;
  }

  static void Emit(object line) { Console.Out.Write(Json.Serialize(line) + "\n"); Console.Out.Flush(); }

  static void Composer(string session) {
    var input = new StreamReader(Console.OpenStandardInput(), new UTF8Encoding(false));
    string line;
    while ((line = input.ReadLine()) != null) {
      if (!line.Contains("\"type\":\"user\"")) continue;
      Log("composer", "turn-start");
      Emit(new { type = "system", subtype = "init", session_id = session, model = "claude-live", tools = new string[0] });
      for (int s = 1; s <= TurnSeconds; s++) {
        Emit(new { type = "stream_event", session_id = session, parent_tool_use_id = (string)null,
          @event = new { type = "content_block_delta", index = 0, delta = new { type = "text_delta", text = "working " + s + "s. " } } });
        Log("composer", "beat " + s);
        Thread.Sleep(1000);
      }
      Emit(new { type = "assistant", session_id = session, message = new { role = "assistant", content = new[] { new { type = "text", text = "LIVE_TURN_DONE" } } } });
      Emit(new { type = "result", subtype = "success", is_error = false, result = "LIVE_TURN_DONE", session_id = session, num_turns = 1,
        total_cost_usd = 0.01, usage = new { input_tokens = 1, output_tokens = 1 } });
      Log("composer", "turn-done");
    }
    Log("composer", "stdin-closed");
  }

  static void Terminal(string session, string settingsPath, bool resume) {
    Log("terminal", (resume ? "resume " : "start ") + session);
    var settings = File.Exists(settingsPath) ? Json.Deserialize<Dictionary<string, object>>(File.ReadAllText(settingsPath)) : null;
    var history = @"C:\hl-live\fake-claude-" + session + ".history";
    Console.Write("\x1b[2J\x1b[H\r\n");
    if (resume && File.Exists(history)) Console.Write("Resumed this conversation:\r\n" + File.ReadAllText(history));
    Console.Write("Type a prompt and press Enter.\r\n> ");
    Hook(settings, "SessionStart", session);
    string line;
    while ((line = Console.ReadLine()) != null) {
      Log("terminal", "input " + line.Length + " chars");
      if (line.Trim().Length == 0) continue;
      Log("terminal", "turn-start");
      File.AppendAllText(history, "> " + line + "\r\n");
      Transcript(session, line);
      Hook(settings, "UserPromptSubmit", session);
      for (int s = 1; s <= TurnSeconds; s++) {
        Console.Write("\r\nworking " + s + "s");
        Log("terminal", "beat " + s);
        Thread.Sleep(1000);
      }
      Console.Write("\r\nLIVE_TURN_DONE\r\n> ");
      File.AppendAllText(history, "LIVE_TURN_DONE\r\n");
      Hook(settings, "Stop", session);
      Log("terminal", "turn-done");
    }
    Log("terminal", "stdin-closed");
  }

  // The app resumes only a conversation whose transcript is where Claude Code keeps it. Written only for the
  // seeded repo, into the default config dir or the harness's scratch one.
  static void Transcript(string session, string prompt) {
    const string repo = @"C:\hl-live\seed\repo";
    if (!string.Equals(Environment.CurrentDirectory, repo, StringComparison.OrdinalIgnoreCase)) return;
    var config = Environment.GetEnvironmentVariable("CLAUDE_CONFIG_DIR");
    if (config == null) config = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".claude");
    else if (!config.StartsWith(@"C:\hl-live\")) return;
    var dir = Path.Combine(config, "projects", "C--hl-live-seed-repo");
    Directory.CreateDirectory(dir);
    Log("terminal", "transcript in " + dir);
    File.AppendAllText(Path.Combine(dir, session + ".jsonl"), Json.Serialize(new { type = "user", sessionId = session, message = new { role = "user", content = prompt } }) + "\n");
  }

  // The app writes each hook as: '<program>' hook claude <Event>
  static void Hook(Dictionary<string, object> settings, string name, string session) {
    try {
      var matchers = (IList)((Dictionary<string, object>)settings["hooks"])[name];
      var hooks = (IList)((Dictionary<string, object>)matchers[0])["hooks"];
      var command = (string)((Dictionary<string, object>)hooks[0])["command"];
      var suffix = " hook claude " + name;
      var program = command.Substring(0, command.Length - suffix.Length).Trim('\'').Replace("'\\''", "'");
      var start = new ProcessStartInfo(program, "hook claude " + name) { UseShellExecute = false, RedirectStandardInput = true, RedirectStandardOutput = true };
      using (var child = Process.Start(start)) {
        child.StandardInput.Write(Json.Serialize(new { session_id = session, hook_event_name = name, source = "startup" }));
        child.StandardInput.Close();
        child.WaitForExit(10000);
        Log("terminal", "hook " + name + " exit=" + (child.HasExited ? child.ExitCode.ToString() : "timeout"));
      }
    } catch (Exception e) { Log("terminal", "hook " + name + " failed: " + e.Message); }
  }
}
