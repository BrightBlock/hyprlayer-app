#!/usr/bin/env node
// Judges one snapshot (mac.sh/win.sh collect): check.mjs <snapshot dir> --expected <expected.json>
//   --version <v> --client <tauri|gpui> --server <v> [--channel <stable|rc|none>]
//   [--server-since <snapshot dir> --server-relation <same|new>] [--logs-since <snapshot dir>] [--swap-from <v>]
// Prints PASS/FAIL/NOTE per check, writes <snapshot>/check.json and exits 1 on any FAIL.
import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { isDeepStrictEqual, parseArgs } from "node:util";

const { values: opt, positionals } = parseArgs({
  allowPositionals: true,
  options: Object.fromEntries(
    ["expected", "version", "client", "server", "channel", "server-since", "server-relation", "logs-since", "swap-from"].map((k) => [k, { type: "string" }]),
  ),
});
const [dir] = positionals;
const json = (path) => JSON.parse(readFileSync(path, "utf8").replace(/^\uFEFF/, ""));
const facts = json(join(dir, "facts.json"));
const expected = json(opt.expected);
const windows = facts.platform === "windows";
const results = [];
const check = (name, pass, detail = "") => results.push({ name, status: pass ? "PASS" : "FAIL", detail });
const note = (name, detail) => results.push({ name, status: "NOTE", detail });

const processes = [facts.processes ?? []].flat();
const baseName = (p) => (p.path ?? p.name ?? "").split(/[\\/]/).pop();
const servers = processes.filter((p) => /hyprlayer-server[^\\/]*( serve)?$/i.test(p.path ?? ""));
const apps = processes.filter((p) => /[\\/]Hyprlayer(\.exe)?$/.test(p.path ?? ""));

// The app and its signature.
if (windows) {
  check("installed version (uninstall entry)", facts.uninstall?.DisplayVersion === opt.version, facts.uninstall?.DisplayVersion);
  check("uninstall entry name", facts.uninstall?.DisplayName === "Hyprlayer Desktop", facts.uninstall?.DisplayName);
  check("install location", facts.uninstall?.InstallLocation?.replaceAll('"', "") === facts.installDir, facts.uninstall?.InstallLocation);
  check("product key points at the install", facts.productKey?.["(default)"] === facts.installDir, facts.productKey?.["(default)"]);
  const names = [facts.installFiles].flat().map((f) => f.name);
  check("install dir holds the app, server and uninstaller", ["Hyprlayer.exe", "hyprlayer-server.exe", "uninstall.exe"].every((n) => names.includes(n)), names.join(" "));
  const parked = names.filter((n) => n.startsWith("hyprlayer-server.exe.old"));
  if (parked.length) note("parked server files", parked.join(" "));
  check("no process runs a parked server", !processes.some((p) => /\.old/.test(p.path ?? "")));
  check("Start menu shortcut targets the install", !facts.startMenu || facts.startMenu === `${facts.installDir}\\Hyprlayer.exe`, facts.startMenu);
  note("Authenticode (expected unsigned for now)", [facts.installFiles].flat().filter((f) => f.signature).map((f) => `${f.name}: ${f.signature}`).join(", "));
  if (opt.client === "gpui" && facts.updateMarker) check("installer's result marker", facts.updateMarker === `ok ${opt.version}`, facts.updateMarker);
} else {
  const s = facts.signature ?? {};
  check("installed version (Info.plist)", facts.version === opt.version, facts.version);
  check("bundle id", facts.bundleId === "ai.brightblock.hyprlayer", facts.bundleId);
  check("codesign --verify --deep --strict", !!s.codesign?.ok, s.codesign?.out);
  check("spctl accepts it as notarized", !!s.spctl?.ok && /Notarized Developer ID/.test(s.spctl.out), s.spctl?.out);
  check("stapled ticket", !!s.stapler?.ok, s.stapler?.out);
  check("TCC carry-over: satisfies the first install's designated requirement", !!s.satisfiesFirstRequirement?.ok, s.satisfiesFirstRequirement?.out);
  check("no leftover bundle beside the app", facts.applications.join() === "Hyprlayer.app", facts.applications.join(" "));
}

// Processes.
check("one app process", apps.length === 1, apps.map((p) => p.pid).join(" "));
check("one server process", servers.length === 1, servers.map((p) => `${p.pid} ${baseName(p)}`).join(" "));
const webviews = processes.filter((p) => p.webview);
if (opt.client === "gpui") check("no orphaned webview processes", webviews.length === 0, `${webviews.length}`);

// The server.
// The server logs its version and pid at start; `status` names neither.
const started = (existsSync(join(dir, "logs")) ? readdirSync(join(dir, "logs")) : [])
  .filter((name) => name.startsWith("hyprlayer-server."))
  .sort()
  .flatMap((name) => [...readFileSync(join(dir, "logs", name), "utf8").matchAll(/hyprlayer-server (\S+) starting: pid (\d+),/g)]);
const version = started.findLast((m) => Number(m[2]) === servers[0]?.pid)?.[1];
check(`server is ${opt.server}`, version === opt.server, version ?? `no start line for pid ${servers[0]?.pid}`);
if (opt["server-since"]) {
  const before = [json(join(opt["server-since"], "facts.json")).processes].flat().filter((p) => /hyprlayer-server/i.test(p.path ?? ""));
  const same = servers.length === 1 && before.length === 1 && servers[0].pid === before[0].pid && servers[0].started === before[0].started;
  check(
    opt["server-relation"] === "same" ? "the running server was not evicted" : "the server was swapped",
    opt["server-relation"] === "same" ? same : !same,
    `before ${before.map((p) => p.pid)} now ${servers.map((p) => p.pid)}`,
  );
}

// The profile.
const profile = join(dir, "profile");
for (const [name, value] of Object.entries(expected.files)) {
  const now = existsSync(join(profile, name)) ? json(join(profile, name)) : null;
  check(`${name} kept`, isDeepStrictEqual(now, value), now ? "" : "missing");
}
const settings = existsSync(join(profile, "settings.json")) ? json(join(profile, "settings.json")) : {};
for (const [path, value] of Object.entries(expected.settings)) {
  const now = path.split(".").reduce((node, key) => node?.[key], settings);
  check(`settings ${path} kept`, isDeepStrictEqual(now, value), JSON.stringify(now));
}
check("seeded Lead rule kept", (settings.agentControl?.lead?.rules ?? []).some((r) => r.id === expected.rule));
check("no settings.json set aside as unreadable", !readdirSync(profile).some((n) => n.startsWith("settings.json.unreadable")));

const scratch = mkdtempSync(join(tmpdir(), "hl-live-db-"));
for (const suffix of ["", "-wal", "-shm"]) {
  const source = join(profile, `hyprlayer.db${suffix}`);
  if (existsSync(source)) copyFileSync(source, join(scratch, `hyprlayer.db${suffix}`));
}
const query = (sql) => execFileSync("sqlite3", [join(scratch, "hyprlayer.db"), sql], { encoding: "utf8" }).trim().split("\n").filter(Boolean);
const rows = expected.rows;
check("seeded project kept", isDeepStrictEqual(query("SELECT path FROM projects ORDER BY path"), rows.projects), query("SELECT path FROM projects").join(" "));
check("seeded workstreams kept", isDeepStrictEqual(query("SELECT id FROM workstreams WHERE id LIKE 'lu-%' AND archived_at IS NULL ORDER BY id"), rows.workstreams));
check("seeded sessions kept", isDeepStrictEqual(query("SELECT id FROM sessions WHERE id LIKE 'lu-%' AND archived_at IS NULL ORDER BY id"), rows.sessions));
check("seeded transcripts kept", query("SELECT count(*) FROM session_events WHERE session_id LIKE 'lu-%'")[0] === String(rows.events));
check("database integrity", query("PRAGMA integrity_check")[0] === "ok");
note("database schema version", query("PRAGMA user_version")[0]);
rmSync(scratch, { recursive: true, force: true });

// The channel file, shared by the 0.9.4 picker and the GPUI client.
const channelPath = join(profile, "native-release-channel.json");
const channel = existsSync(channelPath) ? json(channelPath).channel : "none";
if (opt.channel) check(`channel file says ${opt.channel}`, channel === opt.channel, channel);
else note("channel file", channel);

// Logs: only what appeared since the earlier snapshot.
const logLines = (snapshot) =>
  existsSync(join(snapshot, "logs"))
    ? readdirSync(join(snapshot, "logs")).flatMap((name) =>
        readFileSync(join(snapshot, "logs", name), "utf8").split(/\r?\n/).filter(Boolean).map((line) => `${name}: ${line}`),
      )
    : [];
const seen = new Set(opt["logs-since"] ? logLines(opt["logs-since"]) : []);
const fresh = logLines(dir).filter((line) => !seen.has(line));
// Attaching must not evict: the supervisor says so when it replaces a server instead of attaching to it.
const evicted = fresh.filter((line) => /replacing the running server/.test(line));
check("no server was replaced on attach", evicted.length === 0, evicted.join("\n    "));
if (opt["swap-from"]) {
  const old = opt["swap-from"].replaceAll(".", "\\.");
  const attached = fresh.findIndex((line) => new RegExp(`connected to .*: server ${old},`).test(line));
  const swapped = fresh.findIndex((line) => new RegExp(`updating the server on this machine from ${old}|the server is idle.*updating it`).test(line));
  check(`the new app attached to the running ${opt["swap-from"]} server`, attached >= 0, "no such connect line");
  check("the idle swap replaced it", swapped >= 0, "no idle-swap line");
}
// The level words only, case sensitively: INFO lines quote OS errors.
const bad = fresh.filter((line) => /\bERROR\b|\bFATAL\b|panicked|\[error\]/.test(line));
check("no errors in new log lines", bad.length === 0, bad.slice(0, 10).join("\n    "));
const warnings = fresh.filter((line) => /\bWARN\b|\[warn\]/.test(line));
if (warnings.length) note(`${warnings.length} new warning line(s)`, warnings.slice(0, 10).join("\n    "));
writeFileSync(join(dir, "new-log-lines.txt"), fresh.join("\n") + "\n");

const failed = results.filter((r) => r.status === "FAIL").length;
writeFileSync(join(dir, "check.json"), JSON.stringify({ step: dir, expect: opt, failed, results }, null, 2) + "\n");
for (const r of results) console.log(`${r.status}  ${r.name}${r.detail && r.status !== "PASS" ? `  [${r.detail}]` : ""}`);
console.log(failed ? `FAIL (${failed})` : "PASS");
process.exit(failed ? 1 : 0);
