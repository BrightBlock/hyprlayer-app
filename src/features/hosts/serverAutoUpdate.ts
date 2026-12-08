import { create } from "zustand";
import { persist } from "zustand/middleware";
import { getVersion } from "@tauri-apps/api/app";

import { commands, type ConnectionStatus, type Host, type Session } from "@/lib/bindings";
import type { PtyAgent, PtyAgentState } from "@/lib/domain/agentControl";
import type { Goal } from "@/lib/domain/goals";
import { hostName } from "@/lib/domain/hosts";
import { onServerReconnected } from "@/lib/events";
import { errorMessage, unwrap } from "@/lib/ipc";
import { log } from "@/lib/log";
import { useToast } from "@/lib/toast";
import { holdExits, releaseExits } from "@/features/multiplexer/agentRuntime";
import { cancelPlannedRestart, planRestart } from "./plannedRestart";
import { retryConnection } from "./reconnect";
import { useReconnectStore, type ReconnectSnapshot } from "./reconnectState";
import { runProvision, runUpdate, SERVER_OUTDATED } from "./serverInstall";

export const POLL_MS = 3_000;
// A refused host is read over a fresh ssh run each time.
export const REFUSED_POLL_MS = 30_000;
// A server that comes back still outdated must not be restarted every poll.
const RETRY_MS = 30 * 60_000;
// A server not back by then is an outage, and the bar and toast say so.
export const SETTLE_MS = 30_000;

type AutoUpdate = { enabled: boolean; updating: boolean };

// Machine-local: an outdated server is the one that would have to store it.
export const useServerAutoUpdate = create<AutoUpdate>()(
  persist((): AutoUpdate => ({ enabled: true, updating: false }), {
    name: "hyprlayer:server-auto-update",
    version: 1,
    partialize: (s) => ({ enabled: s.enabled }),
  }),
);

export function setServerAutoUpdate(enabled: boolean): void {
  useServerAutoUpdate.setState({ enabled });
}

export type AgentActivity = { sessions: Session[]; ptyAgents: PtyAgent[]; goals: Goal[] };

// The awaiting states hold a prompt the restart would drop.
const HELD_STATES = new Set<Session["state"]>(["starting", "awaiting_permission", "awaiting_question"]);

// An engine with no hooks reports no state. One the user launched is not listed, so a restart
// can kill it mid-task; one an agent spawned stays `starting` and holds the update until it exits.
const QUIET_PTY_STATES = new Set<PtyAgentState>(["idle", "exited"]);

/** No agent in progress on the server; scripts, plain terminals and the user's own input don't count. */
export function isServerIdle({ sessions, ptyAgents, goals }: AgentActivity): boolean {
  return (
    !sessions.some((s) => s.working === true || HELD_STATES.has(s.state)) &&
    ptyAgents.every((a) => QUIET_PTY_STATES.has(a.state)) &&
    !goals.some((g) => g.status === "running")
  );
}

/** `serverOutdated` also flags a different dev build; only a release pair is a real update. */
export function isReleasePair(serverRelease: string | null, appVersion: string): boolean {
  if (!serverRelease || !appVersion) return false;
  return !serverRelease.includes("+") && !appVersion.includes("+");
}

let retryAfter = 0;
let refusedCheckAfter = 0;
let announce: string | null = null;
let appVersion = "";

onServerReconnected(() => {
  if (announce === null) return;
  useToast.getState().show("Server updated", `Updated the server on ${announce}.`);
  announce = null;
});

async function connectedServerIdle(): Promise<boolean> {
  const [active, ptyAgents, goals] = await Promise.all([
    unwrap(commands.listActiveSessions()),
    unwrap(commands.listPtyAgents(null)),
    unwrap(commands.listGoals(null, true)),
  ]);
  // Only a 0.9.6 server says a session between turns is waiting on a background task.
  const sessions = active.map((a) => ({ ...a.session, working: a.session.working || a.backgroundPending }));
  return isServerIdle({ sessions, ptyAgents, goals });
}

/**
 * A host's download and upload take long enough for an agent to start, and leave its running
 * server alone, so they go first and the check repeats before anything is stopped.
 */
async function idleAfterInstall(host: Host, idle: () => Promise<boolean>): Promise<boolean> {
  const { state } = await unwrap(commands.inspectHostProvisioning(host));
  if (state === "ready") return true;
  await runProvision(host, () => {}).catch((e) => {
    retryAfter = Date.now() + RETRY_MS;
    throw e;
  });
  return (await idle()) && useServerAutoUpdate.getState().enabled;
}

async function tick(): Promise<void> {
  const { enabled, updating } = useServerAutoUpdate.getState();
  const reconnect = useReconnectStore.getState();
  if (!enabled || updating || Date.now() < retryAfter) return;
  if (reconnect.lostAt !== null || reconnect.attempting) return;
  const status = await unwrap(commands.connectionStatus());
  if (status.state !== "connected") return updateRefusedHost(status);
  if (!status.serverOutdated || !isReleasePair(status.serverRelease, appVersion)) return;
  if (!(await connectedServerIdle())) return;
  if (status.host && !(await idleAfterInstall(status.host, connectedServerIdle))) return;
  log.info("server-auto-update", "no agent is in progress");
  await updateServer(status.host, status.serverRelease).catch(() => {});
}

/** A host below this app's minimum leaves the app unusable until it is updated. */
async function updateRefusedHost({ host, error }: ConnectionStatus): Promise<void> {
  if (!host || error?.code !== SERVER_OUTDATED || Date.now() < refusedCheckAfter) return;
  refusedCheckAfter = Date.now() + REFUSED_POLL_MS;
  const inspect = () => unwrap(commands.inspectOutdatedHost(host));
  const activity = await inspect();
  if (!isReleasePair(activity.serverRelease, appVersion) || !isServerIdle(activity)) return;
  if (!(await idleAfterInstall(host, async () => isServerIdle(await inspect())))) return;
  await updateServer(host, activity.serverRelease, false, activity.ptyAgents).catch(() => {});
}

/**
 * Settles once the drop has reconnected, the loop needs the user, or `ms` passes. `lostAt`
 * clears only after the reconnect's status refetch lands, so nothing reads a stale `lost`.
 */
function reconnected(dropped: () => boolean, ms: number): Promise<void> {
  return new Promise((resolve) => {
    const timer = setTimeout(finish, ms);
    const check = (s: ReconnectSnapshot) => {
      if (dropped() && (s.lostAt === null || s.halted !== null || s.keyChanged !== null)) finish();
    };
    const unsubscribe = useReconnectStore.subscribe(check);
    check(useReconnectStore.getState());
    function finish() {
      clearTimeout(timer);
      unsubscribe();
      resolve();
    }
  });
}

// The new server resumes the agents it cut off mid-turn; the idle ones are this app's to restart.
async function idleAgents(known: PtyAgent[] | null): Promise<PtyAgent[]> {
  const agents = known ?? (await unwrap(commands.listPtyAgents(null)).catch(() => []));
  return agents.filter((a) => a.hooked !== false && a.state === "idle");
}

/**
 * Replaces the server with this app's build and restarts the terminal agents that were idle on the
 * old one. `agents` is for a host this app is not connected to.
 */
export async function updateServer(
  host: Host | null,
  from: string | null,
  connected = true,
  agents: PtyAgent[] | null = null,
): Promise<void> {
  if (useServerAutoUpdate.getState().updating) return;
  retryAfter = Date.now() + RETRY_MS;
  const where = host ? hostName(host) : "this machine";
  log.info("server-update", `updating the server on ${where} from ${from ?? "unknown"}`);
  announce = where;
  try {
    // A live connection drops when the server stops, and the reconnect loop starts this app's build.
    await restartKeepingIdleAgents(
      host ? () => runUpdate(host, () => {}) : () => unwrap(commands.restartServer()),
      connected,
      agents,
    );
  } catch (e) {
    announce = null;
    throw e;
  }
}

/** Restarts the connected server as it is, restarting the terminal agents that were idle on it. */
export async function restartServer(): Promise<void> {
  if (useServerAutoUpdate.getState().updating) return;
  log.info("server-restart", "restarting the connected server");
  await restartKeepingIdleAgents(() => unwrap(commands.restartServer()), true, null);
}

/**
 * `updating` holds through the reconnect, so the status bar reads the planned drop as an update
 * rather than an outage.
 */
async function restartKeepingIdleAgents(
  stop: () => Promise<unknown>,
  connected: boolean,
  agents: PtyAgent[] | null,
): Promise<void> {
  useServerAutoUpdate.setState({ updating: true });
  // Subscribed before the call: its drop can land before the call returns.
  let dropped = false;
  const unwatch = useReconnectStore.subscribe((s) => {
    if (s.lostAt !== null) dropped = true;
  });
  let resumed: string[] = [];
  try {
    const before = await idleAgents(agents);
    holdExits(before.map((a) => a.terminalId));
    planRestart();
    await stop();
    if (connected) await reconnected(() => dropped, SETTLE_MS);
    else await retryConnection();
    if (before.length > 0) {
      resumed = await unwrap(commands.resumePtyAgents(before)).catch((e) => {
        log.warn("server-update", "terminal agents were not resumed", e);
        return [];
      });
    }
  } catch (e) {
    cancelPlannedRestart();
    log.warn("server-update", "restart failed", e);
    throw e;
  } finally {
    unwatch();
    releaseExits(resumed);
    useServerAutoUpdate.setState({ updating: false });
  }
}

let checking = false;
let lastFailure = "";

function run(): void {
  if (checking) return;
  checking = true;
  tick()
    .catch((e) => {
      if (errorMessage(e) !== lastFailure) log.info("server-auto-update", "idle check failed", e);
      lastFailure = errorMessage(e);
    })
    .finally(() => {
      checking = false;
    });
}

/** Updates an outdated server at the first check that finds no agent in progress on it. */
export async function startServerAutoUpdate(): Promise<void> {
  // Debug builds flag the server outdated on every rebuild; restarting it would kill the dev server.
  if (import.meta.env.DEV && !import.meta.env.VITE_AUTO_UPDATE_SERVER) return;
  appVersion = await getVersion().catch(() => "");
  run();
  window.setInterval(run, POLL_MS);
}
