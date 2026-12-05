import { describe, expect, it } from "vitest";

import type { SessionEvent } from "@/lib/bindings";

import { activityStatus, nextTurn, recapWanted, type ActivityInput } from "./activityStatus";
import { addUserMessage, initialSessionView, reduceEvent, type TranscriptItem } from "./transcript";

type Tool = Extract<TranscriptItem, { kind: "tool" }>;

const ok = (content = "ok") => ({ content, isError: false });

function tool(name: string, input: Record<string, unknown>, id: string, opts: Partial<Tool> = {}): Tool {
  return { kind: "tool", id: `i-${id}`, toolUseId: id, name, input: JSON.stringify(input), result: null, ...opts };
}

const user = (id = "u1"): TranscriptItem => ({
  kind: "user",
  id,
  text: "go",
  stage: null,
  attachments: [],
  createdAt: null,
  promptName: null,
});

function entry(items: TranscriptItem[], over: Partial<ActivityInput> = {}): ActivityInput {
  return {
    ...initialSessionView("running"),
    streaming: true,
    items,
    workingSince: 1000,
    awaitingSince: null,
    turnAuthor: "self",
    lastTurn: null,
    recap: null,
    ...over,
  };
}

const ctx = { harnessLabel: "Claude Code", otherDevice: null };

const spawned = (id: string) => ok(`Task ID: ${id}`);
const bgAgent = (id = "ag") => tool("Agent", { subagent_type: "foreman", description: "Phase 1" }, id, { result: spawned(id) });
const bgWorkflow = (id = "wf") => tool("Workflow", { description: "fan out" }, id, { result: spawned(id) });
const bgShell = (id = "sh") =>
  tool("Bash", { command: "pnpm dev", run_in_background: true }, id, {
    result: ok(`Command running in background with ID: ${id}.`),
  });
const finished = (id: string): TranscriptItem => ({
  kind: "taskUpdate",
  id: `up-${id}`,
  taskId: id,
  toolUseId: id,
  status: "completed",
});
const VERB = /^(Baked|Brewed|Churned|Cogitated|Cooked|Crunched|Sautéed|Worked) for /;

describe("activityStatus", () => {
  it("is null with no session before start", () => {
    expect(activityStatus(undefined, { ...ctx, started: false })).toBeNull();
  });

  it("says it is connecting before the session attaches", () => {
    expect(activityStatus(undefined, { ...ctx, started: true })?.label).toBe("Connecting to Claude Code…");
    expect(activityStatus(entry([], { state: "starting", streaming: false }), ctx)?.label).toBe(
      "Connecting to Claude Code…",
    );
  });

  it("is null when idle between turns", () => {
    expect(activityStatus(entry([user()], { streaming: false, workingSince: null }), ctx)).toBeNull();
  });

  it("is null once the session has ended", () => {
    expect(activityStatus(entry([user()], { state: "completed", streaming: false }), ctx)).toBeNull();
    expect(activityStatus(entry([user()], { state: "crashed" }), ctx)).toBeNull();
  });

  it("waits on a pending question before anything the stream is doing", () => {
    const s = activityStatus(
      entry([user(), tool("Read", { file_path: "/a.ts" }, "t1")], {
        state: "awaiting_question",
        pendingQuestion: { requestId: "q", questions: [] },
        awaitingSince: 5000,
      }),
      ctx,
    );
    expect(s).toMatchObject({ label: "Waiting for your answer", tone: "wait", since: 5000 });
  });

  it("names the tool awaiting approval", () => {
    const s = activityStatus(
      entry([
        user(),
        { kind: "permission", id: "p", requestId: "r", toolName: "Bash", input: "{}", decision: null },
      ]),
      ctx,
    );
    expect(s).toMatchObject({ label: "Waiting for approval", detail: "Bash", tone: "wait" });
  });

  it("ignores a decided permission", () => {
    const s = activityStatus(
      entry([
        user(),
        { kind: "permission", id: "p", requestId: "r", toolName: "Bash", input: "{}", decision: "allow" },
      ]),
      ctx,
    );
    expect(s?.tone).toBe("work");
  });

  it("credits another device's turn to that device", () => {
    const s = activityStatus(entry([user()], { turnAuthor: "other" }), { ...ctx, otherDevice: "Example Laptop" });
    expect(s?.label).toBe("Example Laptop is working…");
  });

  it("times the whole turn, not just since the last approval", () => {
    expect(activityStatus(entry([user()], { turnSince: 400, workingSince: 1000 }), ctx)?.since).toBe(400);
  });

  it("names the other device while its turn waits for approval, without asking this user", () => {
    const s = activityStatus(
      entry(
        [user(), { kind: "permission", id: "p", requestId: "r", toolName: "Bash", input: "{}", decision: null }],
        { turnAuthor: "other", awaitingSince: 7 },
      ),
      { ...ctx, otherDevice: "buildbox" },
    );
    expect(s).toMatchObject({ label: "buildbox is waiting for approval", tone: "quiet", since: 7 });
  });

  it("names the other device while its turn waits on a question", () => {
    const s = activityStatus(
      entry([user()], { turnAuthor: "other", pendingQuestion: { requestId: "q", questions: [] } }),
      { ...ctx, otherDevice: "buildbox" },
    );
    expect(s).toMatchObject({ label: "buildbox is waiting for an answer", tone: "quiet" });
  });

  it("keeps a foreground subagent's name when a later background agent is running", () => {
    const s = activityStatus(
      entry([
        user(),
        tool("Agent", { subagent_type: "foreman", description: "Phase 1", run_in_background: false }, "fg"),
        tool("Agent", { subagent_type: "scout", description: "look", run_in_background: true }, "bg"),
      ]),
      ctx,
    );
    expect(s?.label).toBe("foreman");
  });

  it("says working while waiting on the first token", () => {
    expect(activityStatus(entry([user()]), ctx)).toMatchObject({ label: "Working…", since: 1000 });
  });

  it("says thinking while the last item is reasoning", () => {
    expect(activityStatus(entry([user(), { kind: "thinking", id: "th", text: "hm" }]), ctx)?.label).toBe(
      "Thinking…",
    );
  });

  it("says writing while the answer streams", () => {
    const items: TranscriptItem[] = [user(), { kind: "assistant", id: "a", text: "Sure", streaming: true }];
    expect(activityStatus(entry(items), ctx)?.label).toBe("Writing…");
  });

  it("names the open tool and its target", () => {
    const s = activityStatus(entry([user(), tool("Read", { file_path: "/repo/src/a.ts" }, "t1")]), ctx);
    expect(s).toMatchObject({ label: "Reading", detail: "a.ts" });
  });

  it("summarizes a running command", () => {
    const s = activityStatus(entry([user(), tool("Bash", { command: "pnpm test" }, "t1")]), ctx);
    expect(s).toMatchObject({ label: "Running", detail: "pnpm test" });
  });

  it("falls back to the tool's display name for unknown tools", () => {
    const s = activityStatus(entry([user(), tool("mcp__linear__get_issue", { id: "X-1" }, "t1")]), {
      ...ctx,
      naming: { mcpServers: ["linear"] },
    });
    expect(s?.label).toBe("Running linear - get_issue (MCP)");
  });

  it("is back to working once the tool finishes", () => {
    const s = activityStatus(entry([user(), tool("Read", { file_path: "/a.ts" }, "t1", { result: ok() })]), ctx);
    expect(s?.label).toBe("Working…");
  });

  it("keeps showing an earlier parallel call that is still open", () => {
    const s = activityStatus(
      entry([
        user(),
        tool("Bash", { command: "cargo build" }, "t1"),
        tool("Read", { file_path: "/a.ts" }, "t2", { result: ok() }),
      ]),
      ctx,
    );
    expect(s).toMatchObject({ label: "Running", detail: "cargo build" });
  });

  it("counts other open parallel calls", () => {
    const s = activityStatus(
      entry([user(), tool("Read", { file_path: "/a.ts" }, "t1"), tool("Read", { file_path: "/b.ts" }, "t2")]),
      ctx,
    );
    expect(s).toMatchObject({ label: "Reading", detail: "b.ts", more: 1 });
  });

  it("skips bookkeeping tools", () => {
    const s = activityStatus(entry([user(), tool("TodoWrite", { todos: [] }, "t1")]), ctx);
    expect(s?.label).toBe("Working…");
  });

  it("does not treat a background spawn as the current step", () => {
    const s = activityStatus(
      entry([user(), tool("Bash", { command: "sleep 99", run_in_background: true }, "t1")]),
      ctx,
    );
    expect(s?.label).toBe("Working…");
  });

  it("ignores open tools from a previous turn", () => {
    const s = activityStatus(entry([tool("Read", { file_path: "/a.ts" }, "t1"), user("u2")]), ctx);
    expect(s?.label).toBe("Working…");
  });

  it("ignores open tools before a relaunch", () => {
    const s = activityStatus(
      entry([user(), tool("Read", { file_path: "/a.ts" }, "t1"), { kind: "relaunched", id: "r" }]),
      ctx,
    );
    expect(s?.label).toBe("Working…");
  });

  describe("a reload for new provider settings", () => {
    const oc = { harnessLabel: "OpenCode", otherDevice: null };
    const RELOADING = "Reloading OpenCode for the new provider settings…";
    const apply = (e: ActivityInput, event: SessionEvent): ActivityInput => ({ ...e, ...reduceEvent(e, event) });
    const label = (e: ActivityInput) => activityStatus(e, oc)?.label;
    const idle = entry([user()], { streaming: false, workingSince: null, lastTurn: { ms: 1_000, endedAt: 5_000 } });
    const RELAUNCH: SessionEvent = { kind: "relaunched", quiet: true, reason: "providerSettings" };
    const INIT: SessionEvent = { kind: "init", claudeSessionId: "ses_1", model: "openai/gpt-5" };

    function sendThenReload(): ActivityInput {
      const sent = { ...idle, ...addUserMessage(idle, "go", null, [], 6_000, null, "c1") };
      return apply(apply(apply(sent, RELAUNCH), INIT), { kind: "userMessage", text: "go", stage: null, clientMessageId: "c1" });
    }

    it("shows from the user's send until the new turn answers", () => {
      const sent = { ...idle, ...addUserMessage(idle, "go", null, [], 6_000, null, "c1") };
      expect(label(apply(sent, RELAUNCH))).toBe(RELOADING);
      const echoed = sendThenReload();
      expect(label(echoed)).toBe(RELOADING);
      expect(label(apply(echoed, { kind: "partialText", text: "Hi", parentId: null }))).toBe("Writing…");
    });

    it("shows for an agent's turn until its message lands", () => {
      const reloading = apply(idle, RELAUNCH);
      expect(label(reloading)).toBe(RELOADING);
      expect(label(apply(apply(reloading, INIT), { kind: "userMessage", text: "go", stage: null }))).toBe("Working…");
    });

    it("ends with a failed reload, and with a turn that wrote nothing", () => {
      const failed = apply(apply(idle, RELAUNCH), { kind: "protocolError", detail: "OpenCode did not restart", raw: "" });
      expect(label(failed)).not.toBe(RELOADING);
      const done: SessionEvent = { kind: "turnDone", costUsd: null, numTurns: null, contextTokens: null };
      expect(label(apply(sendThenReload(), done))).not.toBe(RELOADING);
    });

    it("never shows for a relaunch with no reason", () => {
      expect(label(apply(idle, { kind: "relaunched", quiet: true }))).not.toBe(RELOADING);
    });
  });

  it("reports a foreground subagent with its latest step", () => {
    const s = activityStatus(
      entry([
        user(),
        tool("Agent", { subagent_type: "foreman", description: "Phase 1", run_in_background: false }, "ag"),
        tool("Edit", { file_path: "/repo/x.rs" }, "c1", { parentId: "ag", result: ok() }),
      ]),
      ctx,
    );
    expect(s).toMatchObject({ label: "foreman", detail: "Edit x.rs" });
  });

  it("does not let a subagent's own thinking replace the subagent label", () => {
    const s = activityStatus(
      entry([
        user(),
        tool("Agent", { subagent_type: "foreman", run_in_background: false }, "ag"),
        { kind: "thinking", id: "th", text: "…", parentId: "ag" },
      ]),
      ctx,
    );
    expect(s?.label).toBe("foreman");
  });

  it("says how long the last turn took once idle", () => {
    const endedAt = new Date(2026, 9, 27, 10, 20).getTime();
    const s = activityStatus(
      entry([user()], { streaming: false, workingSince: null, lastTurn: { ms: 243_000, endedAt } }),
      ctx,
    );
    expect(s).toMatchObject({ tone: "quiet", since: null });
    expect(s?.label).toMatch(VERB);
    expect(s?.label).toMatch(/ for 4m 03s$/);
    expect(s?.detail).toMatch(/^done 10:20/);
  });

  it("keeps one verb per turn and varies it across turns", () => {
    const label = (endedAt: number) =>
      activityStatus(entry([user()], { streaming: false, lastTurn: { ms: 1000, endedAt } }), ctx)?.label;
    expect(label(5)).toBe(label(5));
    const verbs = new Set([0, 1, 2, 3, 4, 5, 6, 7].map((n) => label(n)?.split(" ")[0]));
    expect(verbs.size).toBe(8);
  });

  it("waits on background agents instead of saying the turn is done", () => {
    const s = activityStatus(
      entry([user(), bgAgent()], {
        streaming: false,
        lastTurn: { ms: 79_000, endedAt: 50, waiting: { agents: 1, workflows: 0 } },
        waitSince: 10,
        recap: { text: "half done", endedAt: 50 },
      }),
      ctx,
    );
    expect(s).toMatchObject({ label: "Waiting for 1 background agent to finish", detail: null, tone: "quiet", since: null });
    expect(s?.recap).toBeUndefined();
  });

  it("counts agents and workflows the way the CLI words them", () => {
    const waiting = (agents: number, workflows: number) =>
      activityStatus(
        entry([user()], { streaming: false, lastTurn: { ms: 1, endedAt: 2, waiting: { agents, workflows } }, waitSince: 1 }),
        ctx,
      )?.label;
    expect(waiting(2, 1)).toBe("Waiting for 2 background agents and 1 dynamic workflow to finish");
    expect(waiting(0, 2)).toBe("Waiting for 2 dynamic workflows to finish");
  });

  it("names background shells still running after the turn", () => {
    const detail = (items: TranscriptItem[]) =>
      activityStatus(entry([user(), ...items], { streaming: false, lastTurn: { ms: 1000, endedAt: 50 } }), ctx)?.detail;
    expect(detail([bgShell()])).toMatch(/^done .* · 1 shell still running$/);
    expect(detail([bgShell("a"), bgShell("b")])).toMatch(/ · 2 shells still running$/);
  });

  it("carries the recap written for that turn", () => {
    const lastTurn = { ms: 1000, endedAt: 50 };
    const s = activityStatus(
      entry([user()], { streaming: false, lastTurn, recap: { text: "You asked for X; it's done.", endedAt: 50 } }),
      ctx,
    );
    expect(s?.recap).toBe("You asked for X; it's done.");
  });

  it("drops a recap written for an earlier turn", () => {
    const s = activityStatus(
      entry([user()], {
        streaming: false,
        lastTurn: { ms: 1000, endedAt: 90 },
        recap: { text: "stale", endedAt: 50 },
      }),
      ctx,
    );
    expect(s?.recap).toBeUndefined();
  });

  it("never shows a recap on a live turn", () => {
    const s = activityStatus(entry([user()], { recap: { text: "stale", endedAt: 1 } }), ctx);
    expect(s?.recap).toBeUndefined();
  });

  it("lets a live turn replace the last turn's summary", () => {
    const s = activityStatus(entry([user()], { lastTurn: { ms: 1000, endedAt: 1 } }), ctx);
    expect(s?.label).toBe("Working…");
  });

  it("drops the summary once the session ends", () => {
    const s = activityStatus(
      entry([user()], { state: "completed", streaming: false, lastTurn: { ms: 1000, endedAt: 1 } }),
      ctx,
    );
    expect(s).toBeNull();
  });
});

describe("nextTurn", () => {
  const view = (over: Partial<ActivityInput> = {}) => entry([user()], over);
  const idle = view({ streaming: false });
  const streaming = view();
  const approving = view({ streaming: false, state: "awaiting_permission" });

  it("starts timing when the stream starts", () => {
    expect(nextTurn(idle, streaming, 100)).toEqual({ turnSince: 100, lastTurn: null, waitSince: null });
  });

  it("keeps one start across an approval wait", () => {
    const a = { ...streaming, ...nextTurn(idle, streaming, 100) };
    const b = { ...approving, ...nextTurn(a, approving, 200) };
    const c = { ...streaming, ...nextTurn(b, streaming, 300) };
    expect(nextTurn(c, idle, 1100)).toEqual({ turnSince: null, lastTurn: { ms: 1000, endedAt: 1100 }, waitSince: null });
  });

  it("does not count spawning the harness as a turn", () => {
    const starting = view({ state: "starting", streaming: false });
    const t = { ...starting, ...nextTurn(undefined, starting, 100) };
    expect(nextTurn(t, idle, 500)).toEqual({ turnSince: null, lastTurn: null, waitSince: null });
  });

  it("keeps the last summary while idle", () => {
    const done = { ...idle, lastTurn: { ms: 5, endedAt: 9 } };
    expect(nextTurn(done, idle, 50).lastTurn).toEqual({ ms: 5, endedAt: 9 });
  });

  it("keeps the turn running through a mid-turn reload", () => {
    const a = { ...streaming, ...nextTurn(idle, streaming, 100) };
    const reloading = view({ state: "starting" });
    const b = { ...reloading, ...nextTurn(a, reloading, 200) };
    expect(b).toMatchObject({ turnSince: 100, lastTurn: null });
    expect(nextTurn(b, streaming, 300).turnSince).toBe(100);
  });

  it("records nothing for an entry first seen idle", () => {
    expect(nextTurn(undefined, idle, 50)).toEqual({ turnSince: null, lastTurn: null, waitSince: null });
  });

  it("opens a wait when a turn ends with background agents or workflows running", () => {
    const items = [user(), bgAgent(), bgWorkflow()];
    const prev = { ...view({ items }), turnSince: 100 };
    expect(nextTurn(prev, view({ items, streaming: false }), 1000)).toEqual({
      turnSince: null,
      lastTurn: { ms: 900, endedAt: 1000, waiting: { agents: 1, workflows: 1 } },
      waitSince: 100,
    });
  });

  it("does not wait on background shells", () => {
    const items = [user(), bgShell()];
    const prev = { ...view({ items }), turnSince: 100 };
    expect(nextTurn(prev, view({ items, streaming: false }), 1000)).toEqual({
      turnSince: null,
      lastTurn: { ms: 900, endedAt: 1000 },
      waitSince: null,
    });
  });

  it("carries the wait into the follow-up turn", () => {
    const waiting = { ...idle, waitSince: 100 };
    expect(nextTurn(waiting, streaming, 2000)).toEqual({ turnSince: 2000, lastTurn: null, waitSince: 100 });
  });

  it("times the follow-up turn from the start of the turn that waited", () => {
    const items = [user(), bgAgent(), finished("ag"), user("u2")];
    const prev = { ...view({ items }), turnSince: 2000, waitSince: 100 };
    expect(nextTurn(prev, view({ items, streaming: false }), 3000)).toEqual({
      turnSince: null,
      lastTurn: { ms: 2900, endedAt: 3000 },
      waitSince: null,
    });
  });

  it("opens a wait for a live session restored while background agents run", () => {
    const restored = { ...view({ items: [user(), bgAgent()], streaming: false }), live: true };
    expect(nextTurn(undefined, restored, 500)).toEqual({
      turnSince: null,
      lastTurn: { ms: 0, endedAt: 500, waiting: { agents: 1, workflows: 0 } },
      waitSince: 500,
    });
  });

  it("opens no wait for a restored session whose harness is gone", () => {
    const restored = { ...view({ items: [user(), bgAgent()], streaming: false }), live: false };
    expect(nextTurn(undefined, restored, 500)).toEqual({ turnSince: null, lastTurn: null, waitSince: null });
  });

  it("drops the wait when the session ends or the harness respawns", () => {
    const waiting = { ...idle, waitSince: 100 };
    expect(nextTurn(waiting, view({ state: "completed", streaming: false }), 500).waitSince).toBeNull();
    expect(nextTurn(waiting, view({ state: "starting", streaming: false }), 500).waitSince).toBeNull();
  });
});

describe("recapWanted", () => {
  const last = { ms: 1000, endedAt: 50 };
  const ended = entry([user()], { streaming: false });

  it("wants a recap for a turn that just ended", () => {
    expect(recapWanted(null, last, ended)).toBe(true);
  });

  it("does not ask twice for the same turn", () => {
    expect(recapWanted(last, last, ended)).toBe(false);
  });

  it("skips another device's turn", () => {
    expect(recapWanted(null, last, { ...ended, turnAuthor: "other" })).toBe(false);
  });

  it("skips a session that ended, since the bar never shows its recap", () => {
    expect(recapWanted(null, last, { ...ended, state: "crashed" })).toBe(false);
  });

  it("skips a turn still waiting on background work, since the bar shows the wait instead", () => {
    expect(recapWanted(null, { ...last, waiting: { agents: 1, workflows: 0 } }, ended)).toBe(false);
  });

  it("skips turns a running goal drives", () => {
    const goal = { status: "running" } as ActivityInput["goal"];
    expect(recapWanted(null, last, { ...ended, goal })).toBe(false);
  });
});

describe("activityStatus during a compaction", () => {
  it.each([true, false])("says Compacting…, mid-turn or not (streaming %s)", (streaming) => {
    expect(activityStatus(entry([user()], { streaming, compacting: true }), ctx)?.label).toBe("Compacting…");
  });
});
