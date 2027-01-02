// hyprlayer's plugin for a PTY opencode: pipes the session's events to `<ctl> hook opencode`,
// which reports each as a hook signal. One hook at a time, so the server folds them in order.
import { spawn } from "node:child_process";

const CTL = __HYPRLAYER_CTL__;
const HOOK_TIMEOUT_MS = 5000;
const REPORT_TRIES = 3;
const SETTLE_GRACE_MS = 2000;
// Past the server's own hold on a permission ask, which then leaves it to the TUI's dialog.
const HOLD_TIMEOUT_MS = 600 * 1000;
const FORWARDED = new Set([
  "session.created",
  "session.execution.started",
  "session.execution.succeeded",
  "session.execution.failed",
  "session.execution.interrupted",
  "session.tool.called",
  "session.tool.success",
  "session.tool.failed",
  "permission.asked",
  "permission.replied",
  "form.created",
  "form.replied",
  "form.cancelled",
]);
const NOTED = ["session.inbox.enqueued", "session.tool.input.started", "session.text.ended"];

const subagents = new Set();
const running = new Set();
const toolNames = new Map();
const toolInputs = new Map();
const asks = new Map();
const prompts = new Map();
const replies = new Map();
const holders = new Map();
const waiting = new Set();
const runs = new Map();
let queue = Promise.resolve();

// A permission ask's hook holds it for a spawner's decision and prints opencode's reply to it.
// It starts once the reports before it are in, but holds no report behind it; no decision, a dead
// server or the timeout leaves the ask to the TUI's dialog. An ask answered before its turn comes
// is never held, and the answer's report waits for a hold already running to end.
function hold(api, payload) {
  const ask = payload.data;
  waiting.add(ask.id);
  queue = queue.then(() => {
    if (!waiting.delete(ask.id)) return;
    let hook;
    try {
      hook = spawn(CTL, ["hook", "opencode"], {
        stdio: ["pipe", "pipe", "ignore"],
        windowsHide: true,
      });
    } catch {
      return;
    }
    const exited = new Promise((done) => {
      hook.once("exit", done);
      hook.once("error", done);
    });
    holders.set(ask.id, { hook, exited });
    const timer = setTimeout(() => hook.kill(), HOLD_TIMEOUT_MS);
    let out = "";
    hook.stdout.on("data", (chunk) => (out += chunk));
    hook.once("error", () => {});
    hook.once("exit", () => {
      clearTimeout(timer);
      if (holders.get(ask.id)?.hook !== hook) return;
      holders.delete(ask.id);
      const decision = out.trim();
      if (decision !== "once" && decision !== "reject") return;
      api.permission
        ?.reply?.({ sessionID: ask.sessionID, requestID: ask.id, decision })
        ?.catch(() => {});
    });
    hook.stdin.on("error", () => {});
    hook.stdin.end(JSON.stringify(payload));
  });
}

function letGo(id) {
  waiting.delete(id);
  const held = holders.get(id);
  holders.delete(id);
  held?.hook.kill();
  return held?.exited;
}

// One hook run; true once the server took the report.
function send(payload) {
  return new Promise((done) => {
    let hook;
    try {
      hook = spawn(CTL, ["hook", "opencode"], {
        stdio: ["pipe", "ignore", "ignore"],
        windowsHide: true,
      });
    } catch {
      done(false);
      return;
    }
    const timer = setTimeout(() => hook.kill(), HOOK_TIMEOUT_MS);
    const finish = (code) => {
      clearTimeout(timer);
      done(code === 0);
    };
    hook.once("error", () => finish(null));
    hook.once("exit", finish);
    hook.stdin.on("error", () => {});
    hook.stdin.end(JSON.stringify(payload));
  });
}

// In order, each sent again in its place while the server doesn't take it; `still` is asked once
// the reports before it are in.
function report(payload, still = () => true, after) {
  queue = queue.then(async () => {
    await after;
    if (!still()) return;
    for (let tries = 0; tries < REPORT_TRIES && !(await send(payload)); tries++);
  });
}

// opencode's own word that a run is over, whatever of its events reached the server: once the
// session is idle, with no newer run or message for it, the server ends a turn still open there.
function settle(api, session, run) {
  const idle = () => runs.get(session) === run && !prompts.has(session);
  api.session
    ?.wait?.({ sessionID: session })
    ?.then(() =>
      setTimeout(
        () => report({ type: "hyprlayer.idle", data: { sessionID: session } }, idle),
        SETTLE_GRACE_MS,
      ),
    )
    ?.catch(() => {});
}

function take(map, key) {
  const value = map.get(key);
  map.delete(key);
  return value;
}

// Only the plugin sees every event; the hook gets each forwarded one with what it needs of
// the others: whether a subagent sent it, whether the TUI's session has a run going, the
// tool's name and input, the ask a reply answers, the prompt a run starts with and the run's last reply.
function observe(api, event) {
  const data = event.data ?? {};
  const session = data.sessionID ?? data.form?.sessionID;
  switch (event.type) {
    case "session.created":
      if (data.parentID) subagents.add(session);
      break;
    case "session.inbox.enqueued":
      if (data.item?.type === "user") prompts.set(session, data.item.payload?.text);
      return;
    case "session.tool.input.started":
      toolNames.set(data.id, data.name);
      return;
    case "session.text.ended":
      replies.set(session, data.text);
      return;
  }
  if (!FORWARDED.has(event.type)) return;
  const subagent = subagents.has(session);
  const extra = {};
  let after;
  switch (event.type) {
    case "session.execution.started":
      if (!subagent) {
        running.add(session);
        const run = (runs.get(session) ?? 0) + 1;
        runs.set(session, run);
        settle(api, session, run);
      }
      extra.prompt = take(prompts, session);
      replies.delete(session);
      break;
    case "session.execution.succeeded":
      extra.reply = take(replies, session);
      break;
    case "session.tool.called":
      extra.name = toolNames.get(data.id);
      toolInputs.set(data.id, data.input);
      break;
    case "session.tool.success":
    case "session.tool.failed":
      extra.name = take(toolNames, data.id);
      extra.input = take(toolInputs, data.id);
      extra.cwd = process.cwd();
      break;
    case "permission.asked":
      asks.set(data.id, data);
      break;
    case "form.created":
      asks.set(data.form?.id, data.form);
      break;
    case "permission.replied":
      extra.ask = take(asks, data.requestID);
      after = letGo(data.requestID);
      break;
    case "form.replied":
    case "form.cancelled":
      extra.ask = take(asks, data.id);
      break;
  }
  const busy = running.size > 0;
  if (!subagent && event.type.startsWith("session.execution.") && event.type !== "session.execution.started") {
    running.delete(session);
  }
  const payload = { type: event.type, data, subagent, busy, ...extra };
  if (event.type === "permission.asked") hold(api, payload);
  else report(payload, undefined, after);
}

export default {
  id: "hyprlayer",
  setup(api) {
    const stop = new AbortController();
    report({ type: "hyprlayer.ready" });
    (async () => {
      for await (const event of api.event.subscribe({
        types: [...FORWARDED, ...NOTED],
        signal: stop.signal,
      })) {
        observe(api, event);
      }
    })().catch(() => {});
    return () => {
      stop.abort();
      for (const id of [...holders.keys()]) letGo(id);
    };
  },
};
