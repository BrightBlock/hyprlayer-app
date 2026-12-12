// hyprlayer's plugin for a PTY opencode: pipes the session's events to `<ctl> hook opencode`,
// which reports each as a hook signal. One hook at a time, so the server folds them in order.
import { spawn } from "node:child_process";

const CTL = __HYPRLAYER_CTL__;
const HOOK_TIMEOUT_MS = 5000;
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
let queue = Promise.resolve();

function report(payload) {
  queue = queue.then(
    () =>
      new Promise((done) => {
        let hook;
        try {
          hook = spawn(CTL, ["hook", "opencode"], {
            stdio: ["pipe", "ignore", "ignore"],
            windowsHide: true,
          });
        } catch {
          done();
          return;
        }
        const timer = setTimeout(() => hook.kill(), HOOK_TIMEOUT_MS);
        const finish = () => {
          clearTimeout(timer);
          done();
        };
        hook.once("error", finish);
        hook.once("exit", finish);
        hook.stdin.on("error", () => {});
        hook.stdin.end(JSON.stringify(payload));
      }),
  );
}

function take(map, key) {
  const value = map.get(key);
  map.delete(key);
  return value;
}

// Only the plugin sees every event; the hook gets each forwarded one with what it needs of
// the others: whether a subagent sent it, whether the TUI's session has a run going, the
// tool's name and input, the ask a reply answers, the prompt a run starts with and the run's last reply.
function observe(event) {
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
  switch (event.type) {
    case "session.execution.started":
      if (!subagent) running.add(session);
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
  report({ type: event.type, data, subagent, busy, ...extra });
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
        observe(event);
      }
    })().catch(() => {});
    return () => stop.abort();
  },
};
