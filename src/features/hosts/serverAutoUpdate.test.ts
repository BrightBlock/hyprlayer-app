// @vitest-environment jsdom
// Failure modes of a quiet server update, written before the code (1-6 and 19-25 here;
// 7-8 and 15 in HostsDialog.test.tsx; 9-10 in statusBarState.test.ts; 10-12 and 16 in
// StatusBar.test.tsx; 13-14 in hosts.test.ts and ServersSettings.test.tsx; 17-18 in
// ServerDisconnectedNotice.test.tsx):
//  1. `updating` clears on the reconnect event, before its status refetch lands, so the
//     bar flashes the stale `lost` status.
//  2. `updating` clears before the drop is observed (the call returns, the disconnect lands later).
//  3. `updating` never clears when the new server never comes back.
//  4. `updating` hides a halted loop or a changed host key, which only the user can clear.
//  5. `updating` sticks after the restart or install call fails, or that failure is swallowed.
//  6. A second update starts while one is in flight.
//  7. The server dialog renders while an update's planned drop reconnects.
//  8. A refused (too old) host's dialog vanishes during its update, leaving no server behind the app.
//  9. The bar stops reading "connected" while connected.
// 10. The bar reads "offline" or "retrying" through an update's planned drop.
// 11. An outdated server offers no update action, or offers it while updating.
// 12. The update action runs without the confirm that names what it stops.
// 13. A server row omits the version its live connection or last probe reported.
// 14. A server row shows a version for a host it cannot reach.
// 15. A dropped connection opens the server dialog instead of leaving it to the toast and the bar.
// 16. While the connection is down, the bar's server item leads nowhere.
// 17. A changed host key, which only the user can clear, surfaces nowhere without the dialog.
// 18. An update whose server never comes back goes quiet once the bar stops reading "updating".
// 19. With no agent in progress the update still waits, so work starts first.
// 20. An agent finishes and the update waits for a slow poll, or for the user to stop touching the app.
// 21. A remote host's long install runs between the check and the restart, killing an agent that started.
// 22. A fast poll repeats a failed install, or opens ssh to a refused host every few seconds.
// 23. A terminal agent whose tab this launch has not mounted is working, and the restart kills it.
// 24. The server's agents cannot be read, and the update goes ahead as if there were none.
// 25. A refused host's working terminal agent is killed by its unattended update.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { AppError, Session } from "@/lib/bindings";
import type { PtyAgent, PtyAgentState } from "@/lib/domain/agentControl";
import type { Goal, GoalStatus } from "@/lib/domain/goals";
import { isReleasePair, isServerIdle, type AgentActivity } from "./serverAutoUpdate";

const b = vi.hoisted(() => ({
  restartServer: vi.fn(),
  connectionStatus: vi.fn(),
  listActiveSessions: vi.fn(),
  inspectHostProvisioning: vi.fn(),
  listPtyAgents: vi.fn(),
  inspectOutdatedHost: vi.fn(),
  listGoals: vi.fn(),
  resumePtyAgents: vi.fn(),
}));
vi.mock("@/lib/bindings", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/bindings")>();
  return { ...actual, commands: { ...actual.commands, ...b } };
});
const install = vi.hoisted(() => ({
  runUpdate: vi.fn(() => Promise.resolve()),
  runProvision: vi.fn(() => Promise.resolve()),
}));
vi.mock("./serverInstall", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./serverInstall")>()),
  runUpdate: install.runUpdate,
  runProvision: install.runProvision,
}));
vi.mock("@tauri-apps/api/app", () => ({ getVersion: () => Promise.resolve("0.8.12") }));
const tabs = vi.hoisted(() => ({ holdExits: vi.fn(), releaseExits: vi.fn() }));
vi.mock("@/features/multiplexer/agentRuntime", () => tabs);

const session = (patch: Partial<Session>): Session => ({
  id: "s",
  workstreamId: "w",
  stage: "implement",
  harness: "claude",
  permissionMode: "default",
  claudeSessionId: null,
  cwd: "/tmp",
  state: "running",
  model: null,
  costUsd: null,
  startedAt: null,
  endedAt: null,
  exitSummary: null,
  working: false,
  ...patch,
});

const ptyAgent = (state: PtyAgentState): PtyAgent => ({
  terminalId: "t",
  workstreamId: "w",
  engineId: "claude",
  state,
  providerSessionId: null,
  activity: null,
  lastReply: null,
  hooked: true,
});

const goal = (status: GoalStatus) => ({ status }) as Goal;

const QUIET: AgentActivity = { sessions: [], ptyAgents: [], goals: [] };

describe("isServerIdle", () => {
  it("is idle with no agent at all", () => {
    expect(isServerIdle(QUIET)).toBe(true);
  });

  it("treats a live harness between turns as idle", () => {
    expect(isServerIdle({ ...QUIET, sessions: [session({ state: "running", working: false })] })).toBe(true);
  });

  it("is busy while a session is mid-turn", () => {
    expect(isServerIdle({ ...QUIET, sessions: [session({ working: true })] })).toBe(false);
  });

  it.each(["starting", "awaiting_permission", "awaiting_question"] as const)(
    "is busy while a session is %s",
    (state) => {
      expect(isServerIdle({ ...QUIET, sessions: [session({ state, working: false })] })).toBe(false);
    },
  );

  it.each(["starting", "working", "awaiting_permission", "awaiting_question"] as const)(
    "is busy while the server has a %s agent no tab here is bound to",
    (state) => {
      expect(isServerIdle({ ...QUIET, ptyAgents: [ptyAgent("idle"), ptyAgent(state)] })).toBe(false);
    },
  );

  it("is busy while a goal runs, even between its turns", () => {
    expect(isServerIdle({ ...QUIET, goals: [goal("paused"), goal("running")] })).toBe(false);
    expect(isServerIdle({ ...QUIET, goals: [goal("paused")] })).toBe(true);
  });

  it.each(["idle", "exited"] as const)("is idle with only an %s terminal agent on the server", (state) => {
    expect(isServerIdle({ ...QUIET, ptyAgents: [ptyAgent(state)] })).toBe(true);
  });
});

describe("isReleasePair", () => {
  it("allows a release app over a release server", () => {
    expect(isReleasePair("0.8.6", "0.40.0")).toBe(true);
  });

  it("never replaces a dev-installed server", () => {
    expect(isReleasePair("0.8.7+dev.abc123", "0.40.0")).toBe(false);
  });

  it("never pushes a dev-installed app's server", () => {
    expect(isReleasePair("0.8.6", "0.40.0+dev.abc123")).toBe(false);
  });

  it("holds off until both versions are known", () => {
    expect(isReleasePair(null, "0.40.0")).toBe(false);
    expect(isReleasePair("0.8.6", "")).toBe(false);
  });
});

const KEY_CHANGED: AppError = {
  code: "remote_host_key_changed",
  message: "Buildbox presented a different host key.",
  remedy: null,
};

describe("updateServer", () => {
  let update: typeof import("./serverAutoUpdate");
  let reconnect: typeof import("./reconnectState").useReconnectStore;
  let notifyServerReconnected: () => void;

  const updating = () => update.useServerAutoUpdate.getState().updating;
  const drop = () => reconnect.setState({ lostAt: Date.now() });
  // The reconnect loop clears `lostAt` only once its status refetch has landed.
  const refetched = () => reconnect.setState({ lostAt: null });

  beforeEach(async () => {
    vi.useFakeTimers();
    // Module-level update state, so each case gets its own copy.
    vi.resetModules();
    update = await import("./serverAutoUpdate");
    reconnect = (await import("./reconnectState")).useReconnectStore;
    ({ notifyServerReconnected } = await import("@/lib/events"));
    b.restartServer.mockResolvedValue({ status: "ok", data: null });
    b.listPtyAgents.mockResolvedValue({ status: "ok", data: [] });
    b.resumePtyAgents.mockResolvedValue({ status: "ok", data: [] });
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.clearAllMocks();
  });

  it("holds `updating` past the reconnect event until its status refetch lands", async () => {
    const run = update.updateServer(null, "0.8.10");
    await vi.advanceTimersByTimeAsync(0);
    expect(updating()).toBe(true);
    drop();
    notifyServerReconnected();
    expect(updating()).toBe(true);
    refetched();
    await run;
    expect(updating()).toBe(false);
  });

  it("waits for a drop that lands after the call returns", async () => {
    const run = update.updateServer(null, "0.8.10");
    await vi.advanceTimersByTimeAsync(5_000);
    expect(updating()).toBe(true);
    drop();
    expect(updating()).toBe(true);
    refetched();
    await run;
    expect(updating()).toBe(false);
  });

  it("counts a drop that lands before the call returns", async () => {
    b.restartServer.mockImplementation(async () => {
      drop();
      return { status: "ok", data: null };
    });
    const run = update.updateServer(null, "0.8.10");
    await vi.advanceTimersByTimeAsync(0);
    expect(updating()).toBe(true);
    refetched();
    await run;
    expect(updating()).toBe(false);
  });

  it("hands a server that never comes back to the server dialog", async () => {
    const run = update.updateServer(null, "0.8.10");
    await vi.advanceTimersByTimeAsync(0);
    drop();
    await vi.advanceTimersByTimeAsync(update.SETTLE_MS - 1);
    expect(updating()).toBe(true);
    await vi.advanceTimersByTimeAsync(1);
    await run;
    expect(updating()).toBe(false);
  });

  it.each([
    ["a halted loop", { halted: "protocol" as const }],
    ["a changed host key", { keyChanged: KEY_CHANGED }],
  ])("lets go at once for %s, which only the user can clear", async (_, patch) => {
    const run = update.updateServer(null, "0.8.10");
    await vi.advanceTimersByTimeAsync(0);
    drop();
    reconnect.setState(patch);
    await run;
    expect(updating()).toBe(false);
  });

  it("clears `updating` and rethrows when the restart fails", async () => {
    b.restartServer.mockResolvedValue({
      status: "error",
      error: { code: "server_unavailable", message: "The server would not stop.", remedy: null },
    });
    await expect(update.updateServer(null, "0.8.10")).rejects.toMatchObject({
      code: "server_unavailable",
    });
    expect(updating()).toBe(false);
  });

  it("restarts the agents that were idle once the new server is up, and no others", async () => {
    const idle = { ...ptyAgent("idle"), terminalId: "idle" };
    const unhooked = { ...ptyAgent("idle"), terminalId: "plain", hooked: false };
    const exited = { ...ptyAgent("exited"), terminalId: "gone" };
    b.listPtyAgents.mockResolvedValue({ status: "ok", data: [idle, unhooked, exited] });
    b.resumePtyAgents.mockResolvedValue({ status: "ok", data: ["idle"] });
    const run = update.updateServer(null, "0.8.10");
    await vi.advanceTimersByTimeAsync(0);
    expect(tabs.holdExits).toHaveBeenCalledWith(["idle"]);
    drop();
    expect(b.resumePtyAgents).not.toHaveBeenCalled();
    refetched();
    await run;
    expect(b.resumePtyAgents).toHaveBeenCalledWith([idle]);
    expect(tabs.releaseExits).toHaveBeenCalledWith(["idle"]);
  });

  it("brings idle agents back after a plain restart too, without announcing an update", async () => {
    const idle = { ...ptyAgent("idle"), terminalId: "idle" };
    b.listPtyAgents.mockResolvedValue({ status: "ok", data: [idle] });
    b.resumePtyAgents.mockResolvedValue({ status: "ok", data: ["idle"] });
    const run = update.restartServer();
    await vi.advanceTimersByTimeAsync(0);
    expect(updating()).toBe(true);
    expect(b.restartServer).toHaveBeenCalledOnce();
    drop();
    notifyServerReconnected();
    refetched();
    await run;
    expect(b.resumePtyAgents).toHaveBeenCalledWith([idle]);
    expect(tabs.releaseExits).toHaveBeenCalledWith(["idle"]);
    expect(install.runUpdate).not.toHaveBeenCalled();
    const { useToast } = await import("@/lib/toast");
    expect(useToast.getState().visible).toBe(false);
    expect(updating()).toBe(false);
  });

  it("lets the tabs report their exits when the restart fails", async () => {
    b.listPtyAgents.mockResolvedValue({ status: "ok", data: [ptyAgent("idle")] });
    b.restartServer.mockResolvedValue({
      status: "error",
      error: { code: "server_unavailable", message: "The server would not stop.", remedy: null },
    });
    await expect(update.updateServer(null, "0.8.10")).rejects.toBeDefined();
    expect(b.resumePtyAgents).not.toHaveBeenCalled();
    expect(tabs.releaseExits).toHaveBeenCalledWith([]);
  });

  it("never starts a second update while one runs", async () => {
    const first = update.updateServer(null, "0.8.10");
    await update.updateServer(null, "0.8.10");
    await vi.advanceTimersByTimeAsync(0);
    expect(b.restartServer).toHaveBeenCalledTimes(1);
    drop();
    refetched();
    await first;
  });
});

describe("startServerAutoUpdate", () => {
  let update: typeof import("./serverAutoUpdate");
  const ok = <T,>(data: T) => ({ status: "ok", data });
  const failed = {
    status: "error",
    error: { code: "server_unavailable", message: "No answer.", remedy: null },
  };
  const outdated = {
    state: "connected",
    host: null,
    serverVersion: 1,
    serverRelease: "0.8.10",
    serverOutdated: true,
    transcriptSync: false,
    error: null,
  };
  const host = { destination: "buildbox", label: "Buildbox" };
  const refused = {
    ...outdated,
    state: "failed",
    host,
    error: { code: "remote_server_outdated", message: "", remedy: null },
  };
  const hostActivity = (...ptyAgents: PtyAgent[]) =>
    ok({ serverRelease: "0.8.10", sessions: [], runningScripts: [], ptyAgents, goals: [] });
  const start = async () => {
    await update.startServerAutoUpdate();
    await vi.advanceTimersByTimeAsync(0);
  };
  const poll = () => vi.advanceTimersByTimeAsync(update.POLL_MS);

  beforeEach(async () => {
    vi.useFakeTimers();
    vi.stubEnv("VITE_AUTO_UPDATE_SERVER", "1");
    vi.resetModules();
    update = await import("./serverAutoUpdate");
    b.connectionStatus.mockResolvedValue(ok(outdated));
    b.listActiveSessions.mockResolvedValue(ok([]));
    b.listPtyAgents.mockResolvedValue(ok([]));
    b.listGoals.mockResolvedValue(ok([]));
    b.restartServer.mockResolvedValue(ok(null));
    b.inspectHostProvisioning.mockResolvedValue(ok({ state: "ready" }));
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllEnvs();
    vi.clearAllMocks();
  });

  it("updates at the first check that finds no agent in progress", async () => {
    await start();
    expect(b.restartServer).toHaveBeenCalledTimes(1);
  });

  it("updates within one poll of the last agent finishing, whatever the user is doing", async () => {
    b.listActiveSessions.mockResolvedValue(ok([{ session: session({ working: true }) }]));
    await start();
    await poll();
    expect(b.restartServer).not.toHaveBeenCalled();
    window.dispatchEvent(new KeyboardEvent("keydown"));
    b.listActiveSessions.mockResolvedValue(ok([]));
    await poll();
    expect(b.restartServer).toHaveBeenCalledTimes(1);
  });

  it("spares a working terminal agent this launch has not mounted", async () => {
    b.listPtyAgents.mockResolvedValue(ok([ptyAgent("working")]));
    await start();
    await poll();
    expect(b.listPtyAgents).toHaveBeenCalledWith(null);
    expect(b.restartServer).not.toHaveBeenCalled();
  });

  it("holds off while a session between turns waits on a background task", async () => {
    b.listActiveSessions.mockResolvedValue(ok([{ session: session({}), backgroundPending: true }]));
    await start();
    expect(b.restartServer).not.toHaveBeenCalled();
    b.listActiveSessions.mockResolvedValue(ok([{ session: session({}), backgroundPending: false }]));
    await poll();
    expect(b.restartServer).toHaveBeenCalledTimes(1);
  });

  it("holds off while a goal is running", async () => {
    b.listGoals.mockResolvedValue(ok([goal("running")]));
    await start();
    expect(b.listGoals).toHaveBeenCalledWith(null, true);
    expect(b.restartServer).not.toHaveBeenCalled();
  });

  it("skips the update when the server's agents cannot be read", async () => {
    b.listPtyAgents.mockResolvedValue(failed);
    await start();
    await poll();
    expect(b.listPtyAgents).toHaveBeenCalledTimes(2);
    expect(b.restartServer).not.toHaveBeenCalled();
  });

  it("installs on a remote host first, and holds off for an agent that started meanwhile", async () => {
    b.connectionStatus.mockResolvedValue(ok({ ...outdated, host }));
    b.inspectHostProvisioning.mockResolvedValue(ok({ state: "missing" }));
    install.runProvision.mockImplementationOnce(async () => {
      b.listPtyAgents.mockResolvedValue(ok([ptyAgent("working")]));
    });
    await start();
    expect(install.runProvision).toHaveBeenCalledTimes(1);
    expect(install.runUpdate).not.toHaveBeenCalled();
  });

  it("does not retry a failed remote install on the next poll", async () => {
    b.connectionStatus.mockResolvedValue(ok({ ...outdated, host }));
    b.inspectHostProvisioning.mockResolvedValue(ok({ state: "missing" }));
    install.runProvision.mockRejectedValueOnce(new Error("no space"));
    await start();
    await poll();
    expect(install.runProvision).toHaveBeenCalledTimes(1);
    expect(install.runUpdate).not.toHaveBeenCalled();
  });

  it.each([
    ["working", 0],
    ["idle", 1],
  ] as const)("updates a refused host with a %s terminal agent %i times", async (state, updates) => {
    b.connectionStatus.mockResolvedValue(ok(refused));
    b.inspectOutdatedHost.mockResolvedValue(hostActivity(ptyAgent(state)));
    await start();
    expect(b.inspectOutdatedHost).toHaveBeenCalled();
    expect(install.runUpdate).toHaveBeenCalledTimes(updates);
  });

  it("reads a refused host less often than it polls", async () => {
    b.connectionStatus.mockResolvedValue(ok(refused));
    b.inspectOutdatedHost.mockResolvedValue(hostActivity(ptyAgent("working")));
    await start();
    await vi.advanceTimersByTimeAsync(update.REFUSED_POLL_MS - 1);
    expect(b.inspectOutdatedHost).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(update.POLL_MS);
    expect(b.inspectOutdatedHost).toHaveBeenCalledTimes(2);
  });
});
