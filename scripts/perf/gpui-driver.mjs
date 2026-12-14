#!/usr/bin/env node
// Runs a perf scenario against the GPUI client over its drive bridge and writes the client report
// Writes the perf probe CSV. The client is built with `--features perf-probe`.
// Env: HYPRLAYER_PERF_SCENARIO (file), HYPRLAYER_PERF_REPORT, HYPRLAYER_PERF_PHASE_DIR,
// HYPRLAYER_PERF_BIGFILE, HYPRLAYER_PERF_TERMINALS (csv), PERF_DATA_DIR (the client's data dir),
// PERF_FIXTURE (fixture.json).

import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { createConnection } from "node:net";
import { join } from "node:path";

const env = process.env;
const scenario = JSON.parse(readFileSync(env.HYPRLAYER_PERF_SCENARIO, "utf8"));
const phaseDir = env.HYPRLAYER_PERF_PHASE_DIR;
const reportPath = env.HYPRLAYER_PERF_REPORT;
const bigFile = env.HYPRLAYER_PERF_BIGFILE ?? "";
const terminals = (env.HYPRLAYER_PERF_TERMINALS ?? "").split(",").filter(Boolean);
const dataDir = env.PERF_DATA_DIR;
const fixture = JSON.parse(readFileSync(env.PERF_FIXTURE, "utf8").split("\n").find((l) => l.startsWith("{")));
const readText = (p) => {
  try {
    return readFileSync(p, "utf8");
  } catch {
    return "";
  }
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const round = (n) => Math.round(n * 100) / 100;
const metrics = {};
const proof = {};
const errors = [];

class Bridge {
  constructor(path) {
    this.sock = createConnection(path);
    this.buf = "";
    this.waiting = [];
    this.sock.on("data", (d) => {
      this.buf += d;
      let i;
      while ((i = this.buf.indexOf("\n")) >= 0) {
        const line = this.buf.slice(0, i);
        this.buf = this.buf.slice(i + 1);
        this.waiting.shift()?.(JSON.parse(line));
      }
    });
    this.sock.on("error", () => {});
  }
  ask(request, timeoutMs = 60_000) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`${request.op}: no answer in ${timeoutMs} ms`)), timeoutMs);
      this.waiting.push((v) => {
        clearTimeout(timer);
        resolve(v);
      });
      this.sock.write(`${JSON.stringify(request)}\n`);
    });
  }
}

async function connect() {
  const pointer = join(dataDir, "native-drive-socket");
  for (let i = 0; i < 600; i++) {
    if (existsSync(pointer)) {
      const path = readFileSync(pointer, "utf8").trim();
      try {
        const b = new Bridge(path);
        await new Promise((res, rej) => {
          b.sock.once("connect", res);
          b.sock.once("error", rej);
        });
        return b;
      } catch {}
    }
    await sleep(50);
  }
  throw new Error("the drive bridge never appeared");
}

const bridge = await connect();
// A second connection for ops that answer late.
const side = await connect();
const ask = (request, t) => bridge.ask(request, t);
const state = async () => ask({ op: "state" });
const stats = async () => ask({ op: "perf-stats" });

async function phase(name) {
  writeFileSync(join(phaseDir, `phase-${name}`), "");
  for (let i = 0; i < 600 && !existsSync(join(phaseDir, `ack-${name}`)); i++) await sleep(100);
}

async function until(label, check, ms = 60_000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    const v = await check();
    if (v) return v;
    await sleep(50);
  }
  throw new Error(`${label}: not true within ${ms} ms`);
}

const num = (step, key, fallback) => (typeof step[key] === "number" ? step[key] : fallback);

function record(prefix, f) {
  if (!f.ok) throw new Error(`${prefix}: ${f.error}`);
  metrics[`${prefix}.frames`] = f.frames;
  metrics[`${prefix}.p50_ms`] = f.p50;
  metrics[`${prefix}.p95_ms`] = f.p95;
  metrics[`${prefix}.p99_ms`] = f.p99;
  metrics[`${prefix}.max_ms`] = f.max;
  metrics[`${prefix}.over33_pct`] = f.over33Pct;
  if (f.scrollTravelPx != null) proof[`${prefix}.travel_px`] = f.scrollTravelPx;
}

const frames = (req) => ask({ op: "perf-frames", ...req }, (req.secs ?? 10) * 1000 + 30_000);

// The fixture's workstream, shown, with its session opened from the status bar's sessions list.
async function clickWhenPainted(id, ms = 30_000) {
  await until(`${id} painted`, async () => (await ask({ op: "click", id })).ok, ms);
}

async function openTranscript() {
  await ask({ op: "resize", width: 1500, height: 900 });
  await clickWhenPainted(`workstreams:${fixture.workstreamId}`);
  await clickWhenPainted("status-sessions");
  await clickWhenPainted(`sessions:${fixture.sessionId}`);
  const t = await until("transcript rows", async () => {
    const s = await state();
    return (s.session?.rows?.length ?? 0) > 0 && s;
  });
  proof.transcript = { rows: t.session.rows.length };
}

// One pane holds the session and the terminal as tabs; a step shows the tab it measures.
async function showTab(kind) {
  const s = await state();
  const pane = s.shell.tabs.panes[0];
  const tab = pane.tabs.find((t) => (kind === "session" ? t.kind === "session" && t.key === fixture.sessionId : t.kind !== "session"));
  if (!tab) throw new Error(`no ${kind} tab`);
  for (let i = 0; i < 10; i++) {
    const now = (await state()).shell.tabs.panes[0];
    if (now.active === tab.id) break;
    await clickWhenPainted(`tab:${pane.id}:${tab.id}`);
    await sleep(300);
  }
  if ((await state()).shell.tabs.panes[0].active !== tab.id) throw new Error(`${kind} tab ${tab.id} never became active`);
}

async function openTerminal(id) {
  const r = await ask({ op: "terminal-open", kind: "attach", terminal: id });
  if (!r.ok) throw new Error(`terminal-open: ${JSON.stringify(r)}`);
  await until("terminal frame", async () => (await stats()).framesAcked > 0);
}

async function terminalRun(command, marker, timeoutMs) {
  const r = await ask({ op: "perf-type", text: `${command}\r`, needle: marker, timeoutMs }, timeoutMs + 10_000);
  if (!r.ok) throw new Error(r.error);
  return round(r.wallMs);
}

const quantile = (xs, p) => {
  const s = [...xs].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.floor(s.length * p))] ?? 0;
};

async function sendMessage(text) {
  await ask({ op: "type", text });
  await ask({ op: "key", keystroke: "enter" });
}

async function transcriptShows(text) {
  const t = await state();
  return JSON.stringify(t.session?.rows ?? []).includes(text);
}

async function tokenStream(secs) {
  await sendMessage("PERF_STREAM");
  const f = await frames({ mode: "none", secs });
  const end = Date.now() + 30_000;
  while (!(await transcriptShows("PERF_STREAM_END")) && Date.now() < end) await sleep(200);
  if (!(await transcriptShows("PERF_STREAM_END"))) errors.push("the token stream never finished");
  return f;
}

async function run() {
  const terminal = terminals[0];
  for (const step of scenario.steps) {
    const label = step.do;
    try {
      switch (label) {
        case "first_interactive": {
          const s = await until("first interactive", async () => (await stats()).firstInteractiveNs > 0 && (await stats()));
          if (s.t0Ns) metrics["m1.first_interactive_ms"] = round((s.firstInteractiveNs - s.t0Ns) / 1e6);
          break;
        }
        case "open_transcript":
          await openTranscript();
          break;
        case "open_terminal":
          await openTerminal(terminal);
          break;
        case "terminal_memory": {
          // PSS after each of the fixture's terminals gets a view with a full scrollback.
          const pss = () => Number(readText(`/proc/${env.PERF_APP_PID}/smaps_rollup`).match(/^Pss:\s+(\d+)/m)?.[1] ?? 0) / 1024;
          const held = [Math.round(pss() * 10) / 10];
          for (const [i, id] of terminals.entries()) {
            await openTerminal(id);
            await sleep(1000);
            await terminalRun(`seq 1 6000; printf 'PERF_%s\\n' VIEW_${i}_END`, `PERF_VIEW_${i}_END`, 60_000);
            await sleep(3000);
            held.push(Math.round(pss() * 10) / 10);
          }
          proof.terminalViewPssMb = held;
          break;
        }
        case "graph_state": {
          const graph = (await state()).shell.dashboard?.graph;
          proof.graph = graph ? { hub: graph.hub, pulse: graph.pulse, pulses: graph.pulses, nodes: graph.nodes?.length ?? graph.nodes } : null;
          break;
        }
        case "steady_cursor": {
          const r = await ask({ op: "perf-steady-cursor" });
          if (!r.ok) throw new Error(r.error);
          break;
        }
        case "settle":
          await sleep(num(step, "secs", 60) * 1000);
          await phase(String(step.phase ?? "settled"));
          break;
        case "scroll":
          await showTab("session");
          await phase("scroll_begin");
          record("m3.scroll", await frames({ mode: "scroll", secs: num(step, "secs", 10), pxPerSec: num(step, "pxPerSec", 1500) }));
          await phase("scroll_end");
          break;
        case "resize_drag":
          await showTab("session");
          await phase("resize_drag_begin");
          record(
            "m3.resize",
            await frames({ mode: "resize", secs: num(step, "secs", 10), minWidth: num(step, "minWidth", 1100), maxWidth: num(step, "maxWidth", 1500), height: num(step, "height", 900) }),
          );
          await phase("resize_drag_end");
          break;
        case "token_stream":
          await showTab("session");
          await phase("token_stream_begin");
          record("m3.stream", await tokenStream(num(step, "secs", 10)));
          await phase("token_stream_end");
          break;
        case "terminal": {
          await showTab("terminal");
          const name = String(step.name);
          const command = String(step.command).replace("$BIGFILE", bigFile);
          const marker = `PERF_${name.toUpperCase()}_END`;
          await phase(`${name}_begin`);
          const before = await stats();
          const startedUs = Date.now() * 1000;
          const wall = await terminalRun(`${command}; printf 'PERF_%s\\n' ${name.toUpperCase()}_END`, marker, 180_000);
          const after = await stats();
          await phase(`${name}_end`);
          metrics[`m4.${name}.wall_ms`] = wall;
          proof[`m4.${name}.bytes_acked`] = after.bytesAcked - before.bytesAcked;
          proof[`m4.${name}.started_us`] = startedUs;
          proof[`m4.${name}.frames_acked`] = after.framesAcked - before.framesAcked;
          proof[`m4.${name}.client_ns`] = Object.fromEntries(Object.entries(after.ns).map(([k, v]) => [k, v - before.ns[k]]));
          proof[`m4.${name}.marker_seen`] = true;
          break;
        }
        case "rpc": {
          proof.rpc = await ask({ op: "perf-rpc", samples: num(step, "samples", 200), projectPath: fixture.project.path ?? fixture.project });
          break;
        }
        case "echo_latency": {
          await showTab("terminal");
          const times = [];
          for (let i = 0; i < num(step, "samples", 30); i++) {
            try {
              times.push(await terminalRun("Q", "Q", 5_000).catch((e) => Promise.reject(e)));
            } catch (e) {
              errors.push(String(e));
            }
            await ask({ op: "terminal-type", text: "\x7f" });
            await sleep(150);
          }
          metrics["m5.echo_p50_ms"] = round(quantile(times, 0.5));
          metrics["m5.echo_p95_ms"] = round(quantile(times, 0.95));
          proof["m5.samples"] = times.length;
          break;
        }
        case "soak": {
          const until_ = Date.now() + num(step, "secs", 600) * 1000;
          let rounds = 0;
          while (Date.now() < until_) {
            await showTab("session");
            await frames({ mode: "scroll", secs: 8, pxPerSec: 1500 });
            await tokenStream(6);
            await showTab("terminal");
            await terminalRun("seq 1 100000; printf 'PERF_%s\\n' SOAK_END", "PERF_SOAK_END", 90_000);
            rounds += 1;
            const pss = Number(readText(`/proc/${env.PERF_APP_PID}/smaps_rollup`).match(/^Pss:\s+(\d+)/m)?.[1] ?? 0);
            (proof.soakPss ??= []).push({ round: rounds, pssMb: Math.round(pss / 102.4) / 10 });
          }
          proof["soak.rounds"] = rounds;
          await phase("soaked");
          break;
        }
        case "home_frames": {
          await clickWhenPainted("rail-home");
          await sleep(500);
          await phase("home_frames_begin");
          const f = await frames({ mode: "none", secs: num(step, "secs", 10) });
          await phase("home_frames_end");
          record("home.frames", f);
          break;
        }
        case "wait_go": {
          const go = join(phaseDir, "go");
          await until("go", async () => existsSync(go), num(step, "secs", 900) * 1000);
          break;
        }
        case "idle_frames": {
          const a = await stats();
          await sleep(num(step, "secs", 30) * 1000);
          const b = await stats();
          metrics[`idle.${step.name ?? "idle"}.renders`] = b.renders - a.renders;
          break;
        }
        default:
          throw new Error(`unknown step ${label}`);
      }
    } catch (e) {
      errors.push(`${label}: ${String(e)}`);
    }
  }
  const s = await stats();
  proof["terminal.frames_acked"] = s.framesAcked;
  proof["terminal.bytes_acked"] = s.bytesAcked;
  proof.renders = s.renders;
}

await run();
writeFileSync(reportPath, JSON.stringify({ client: "gpui", scenario: scenario.name, errors, metrics, proof }, null, 2));
process.exit(0);
