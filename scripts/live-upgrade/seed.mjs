#!/usr/bin/env node
// Seeds a copy of a profile in place, using only what Tauri 0.9.3 knows:
//   seed.mjs profile <dir> <repo path> <worktree path> <separator>
//   seed.mjs lead    <dir> <repo path>   the Lead choices that arrived after 0.9.3
//   seed.mjs files   <dir>               the files to write before the first server start
// and records what a later snapshot must still hold in <dir>/expected.json.
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const [mode, dir, repo, worktree, separator] = process.argv.slice(2);
const read = (name) => JSON.parse(readFileSync(join(dir, name), "utf8"));
const write = (name, value) => writeFileSync(join(dir, name), JSON.stringify(value, null, 2) + "\n");
const expected = existsSync(join(dir, "expected.json")) ? read("expected.json") : {};

const files = {
  "hosts.json": { hosts: [{ destination: "seed@seeded-host.invalid", label: "Seeded host" }], active: null, localProfile: null },
  // Another sign-in pool than the release's, so the app reads it as signed out and never rewrites it.
  "account.json": {
    clientId: "live-upgrade-seed",
    loginUrl: "https://login.invalid",
    accessToken: "seeded-access-token",
    refreshToken: "seeded-refresh-token",
    expiresAt: 4102444800,
    name: "Seeded User",
    email: "seeded@example.invalid",
  },
  // Marked done, so a first start never edits the machine's OpenCode config.
  "runtime-migrations.json": { version: 1, completed: { opencode_remove_github_copilot_default_v1: { completedAt: 1 } } },
};

const quote = (value) => (value === null ? "NULL" : typeof value === "number" ? value : `'${String(value).replaceAll("'", "''")}'`);
const insert = (table, row) => `INSERT INTO ${table} (${Object.keys(row).join(",")}) VALUES (${Object.values(row).map(quote).join(",")});`;

const database = () => {
  const now = Date.now() - 3_600_000;
  const workstream = (id, title, path, mode, branch) =>
    insert("workstreams", {
      id, project_path: repo, title, slug: id, branch, worktree_path: path, base_branch: "main",
      worktree_mode: mode, created_at: now, updated_at: now,
    });
  const session = (id, workstreamId, title, cwd, harness) => {
    const events = [
      { kind: "userMessage", text: `Question for ${title}`, stage: "general" },
      { kind: "assistantText", text: `Seeded answer for ${title}.`, parentId: null },
      { kind: "turnDone", costUsd: null, numTurns: 1, contextTokens: null },
    ];
    return [
      insert("sessions", {
        id, workstream_id: workstreamId, stage: "general", cwd, state: "completed", harness, title,
        started_at: now, ended_at: now + 60_000, rev: 2,
      }),
      ...events.map((event, seq) =>
        insert("session_events", { session_id: id, seq, kind: event.kind, payload: JSON.stringify(event), created_at: now + seq }),
      ),
    ];
  };
  return [
    "PRAGMA foreign_keys=ON;",
    "BEGIN;",
    insert("projects", { path: repo, name: "upgrade-seed", created_at: now, source: "folder" }),
    workstream("lu-ws-main", "Seeded main workstream", repo, "inplace", "main"),
    workstream("lu-ws-branch", "Seeded branch workstream", worktree, "isolated", "seed-branch"),
    ...session("lu-session-one", "lu-ws-main", "Seeded session one", repo, "claude"),
    ...session("lu-session-two", "lu-ws-branch", "Seeded session two", worktree, "codex"),
    "COMMIT;",
    "PRAGMA wal_checkpoint(TRUNCATE);",
  ].join("\n");
};

if (mode === "files") {
  Object.entries(files).forEach(([name, value]) => write(name, value));
} else if (mode === "profile") {
  execFileSync("sqlite3", ["-bail", join(dir, "hyprlayer.db")], { input: database() });
  const settings = read("settings.json");
  const control = settings.agentControl;
  control.maxLiveChildren = 7;
  control.lead.maxLiveChildren = 5;
  control.lead.rules = [...(control.lead.rules ?? []), { id: "lu-rule", title: "Seeded rule", text: "Kept across upgrades.", enabled: true }];
  control.lead.projects = { [repo]: "inherit_only" };
  if (process.env.HL_LIVE_CLAUDE) settings.binaryOverrides = { ...settings.binaryOverrides, claude: process.env.HL_LIVE_CLAUDE };
  // A terminal agent runs its engine command through the shell, past the binary override.
  if (process.env.HL_LIVE_CLAUDE && process.env.HL_LIVE_PTY) {
    settings.multiplexer.enabled = true;
    settings.multiplexer.engines.find((engine) => engine.id === "claude-code").command = process.env.HL_LIVE_CLAUDE;
  }
  write("settings.json", settings);
  Object.entries(files).forEach(([name, value]) => write(name, value));
  write("expected.json", {
    files: ["hosts.json", "account.json"].reduce((all, name) => ({ ...all, [name]: files[name] }), {}),
    settings: {
      "agentControl.maxLiveChildren": 7,
      "agentControl.lead.maxLiveChildren": 5,
      "agentControl.lead.projects": { [repo]: "inherit_only" },
    },
    rule: "lu-rule",
    rows: {
      projects: [repo],
      workstreams: ["lu-ws-branch", "lu-ws-main"],
      sessions: ["lu-session-one", "lu-session-two"],
      events: 6,
    },
    separator,
  });
} else if (mode === "lead") {
  const settings = read("settings.json");
  const lead = {
    harness: "codex",
    projectHarnesses: { [repo]: "claude" },
    engineModels: { claude: { model: "opus", effort: "high" }, codex: { model: "gpt-5.4", effort: null } },
  };
  Object.assign(settings.agentControl.lead, lead);
  write("settings.json", settings);
  Object.assign(expected.settings, Object.fromEntries(Object.entries(lead).map(([k, v]) => [`agentControl.lead.${k}`, v])));
  write("expected.json", expected);
} else {
  throw new Error(`unknown mode ${mode}`);
}
