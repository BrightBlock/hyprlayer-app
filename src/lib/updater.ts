
import { create } from "zustand";
import { persist } from "zustand/middleware";
import { relaunch } from "@tauri-apps/plugin-process";
import { getVersion } from "@tauri-apps/api/app";

import {
  commands,
  type AvailableUpdate,
  type PackageCommands,
  type ReleaseChannel,
  type ReleaseNotes,
} from "./bindings";
import { openSettings } from "./appNav";
import { unwrap } from "./ipc";
import { log } from "./log";
import { flushPersistedWrites } from "./persistedStorage";
import { IS_LINUX } from "./platform";
import { useToast } from "./toast";

/** Only when the server can't answer: the published URL redirects without CORS headers, which a webview won't follow. */
export const CHANGELOG_FALLBACK_URL = "https://www.hyprlayer.dev/updates/changelog.json";
const CHANGELOG_TIMEOUT_MS = 10_000;
const CHECK_INTERVAL_MS = 3 * 60 * 60 * 1000;

type Installing = "downloading" | "installing" | null;

export const CAN_SELF_INSTALL = !IS_LINUX;

export function isNewerVersion(a: string, b: string): boolean {
  const pa = a.split(".").map(Number);
  const pb = b.split(".").map(Number);
  if (pa.length !== 3 || pb.length !== 3) return false;
  if ([...pa, ...pb].some((n) => !Number.isInteger(n) || n < 0)) return false;
  for (let i = 0; i < 3; i++) {
    if (pa[i] !== pb[i]) return pa[i] > pb[i];
  }
  return false;
}

interface UpdateState {
  currentVersion: string;
  pendingVersion: string | null;
  /** Linux: the install commands, when a manifest named the packages. */
  packages: PackageCommands | null;
  channel: ReleaseChannel;
  changelog: ReleaseNotes[] | null;
  installing: Installing;
  dismissedVersion: string;
  lastChecked: number | null;

  init: () => void;
  checkNow: () => Promise<"available" | "uptodate" | "error">;
  install: () => Promise<void>;
  setChannel: (channel: ReleaseChannel) => Promise<void>;
  dismissUpdate: () => void;
}

let _initialized = false;
let toastedVersion: string | null = null;
// Bumped by a channel switch, so a check already in flight is dropped.
let generation = 0;

type Set = (p: Partial<UpdateState>) => void;
type Get = () => UpdateState;

async function findPending(set: Set, get: Get): Promise<AvailableUpdate | null> {
  const changelog = refreshChangelog(set);
  const found = await unwrap(commands.checkForUpdate());
  // The toast reads the changelog, so it has to land before the version does.
  await changelog;
  if (found || !IS_LINUX) return found;
  const current = await getVersion().catch(() => "");
  // A Dev pre-release can head the shared changelog above the newest stable.
  const latest = get().changelog?.find((e) => !e.version.includes("-"))?.version;
  return current && latest && isNewerVersion(latest, current) ? { version: latest, packages: null } : null;
}

/** `null` when a channel switch overtook the check. */
async function runCheck(set: Set, get: Get): Promise<{ version: string | null } | null> {
  const started = generation;
  const found = await findPending(set, get);
  if (started !== generation) return null;
  const version = found?.version ?? null;
  set({ pendingVersion: version, packages: found?.packages ?? null, lastChecked: Date.now() });
  return { version };
}

async function refreshChangelog(set: Set): Promise<void> {
  const versions = (await fromServer()) ?? (await fromWebview());
  if (versions) set({ changelog: versions });
}

async function fromServer(): Promise<ReleaseNotes[] | null> {
  try {
    const res = await commands.getReleaseNotes();
    // A staging run must never read the published changelog in its place.
    if (res.status === "error" && res.error.code === "update_staging_unreachable") return [];
    return res.status === "ok" && res.data.length ? res.data : null;
  } catch (e) {
    log.warn("updater", "server changelog read failed", e);
    return null;
  }
}

async function fromWebview(): Promise<ReleaseNotes[] | null> {
  try {
    const res = await fetch(CHANGELOG_FALLBACK_URL, {
      cache: "no-cache",
      signal: AbortSignal.timeout(CHANGELOG_TIMEOUT_MS),
    });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const json = await res.json();
    return Array.isArray(json?.versions) ? json.versions.map(normalize) : null;
  } catch (e) {
    log.warn("updater", "changelog fetch failed", e);
    return null;
  }
}

function normalize(v: Partial<ReleaseNotes>): ReleaseNotes {
  return {
    version: String(v.version ?? ""),
    date: String(v.date ?? ""),
    summary: String(v.summary ?? ""),
    notes: Array.isArray(v.notes) ? v.notes.map(String) : [],
  };
}

export const useUpdate = create<UpdateState>()(
  persist(
    (set, get) => ({
      currentVersion: "",
      pendingVersion: null,
      packages: null,
      channel: "stable",
      changelog: null,
      installing: null,
      dismissedVersion: "",
      lastChecked: null,

      init: () => {
        if (_initialized) return;
        _initialized = true;

        getVersion()
          .then((v) => set({ currentVersion: v }))
          .catch(() => {
          });
        unwrap(commands.getReleaseChannel())
          .then((channel) => set({ channel }))
          .catch((e) => log.warn("updater", "release channel read failed", e));

        if (import.meta.env.DEV) {
          if (import.meta.env.VITE_MOCK_UPDATE) {
            set({
              currentVersion: "0.1.0",
              pendingVersion: "9.9.9",
              changelog: [
                {
                  version: "9.9.9",
                  date: "2026-12-02",
                  summary: "Agents see and answer their children's prompts, and status dots stay live.",
                  notes: [
                    "An agent that spawned others now hears their questions, permission asks and turn-end reports as they happen, and can read and answer a waiting prompt itself, in chat or terminal agents.",
                    "Sidebar status dots and the Lead Engineer's steps stay live for sessions no window is showing.",
                    "The pull request card is down to two rows: the branch and its base, then the actions.",
                    "Terminals keep wrapped lines intact when you scroll back.",
                  ],
                },
              ],
            });
            toastedVersion = "9.9.9";
            showUpdateToast();
          }
          return;
        }

        const probe = async () => {
          try {
            const v = (await runCheck(set, get))?.version;
            if (v && v !== toastedVersion && v !== get().dismissedVersion) {
              toastedVersion = v;
              log.info("updater", `version ${v} is available`);
              showUpdateToast();
            }
          } catch (e) {
            log.warn("updater", "check failed", e);
          }
        };
        void probe();
        window.setInterval(() => void probe(), CHECK_INTERVAL_MS);
      },

      checkNow: async () => {
        if (import.meta.env.DEV) {
          if (import.meta.env.VITE_MOCK_UPDATE) {
            set({ currentVersion: "0.1.0", pendingVersion: "9.9.9", lastChecked: Date.now() });
            return "available";
          }
          set({ lastChecked: Date.now() });
          return "uptodate";
        }
        try {
          const checked = await runCheck(set, get);
          return checked?.version ? "available" : "uptodate";
        } catch (e) {
          log.warn("updater", "manual check failed", e);
          return "error";
        }
      },

      install: async () => {
        const version = get().pendingVersion;
        if (!CAN_SELF_INSTALL || !version || get().installing) return;
        set({ installing: "downloading" });
        log.info("updater", `installing ${version}`);
        try {
          // The Windows installer ends the process from inside the install.
          flushPersistedWrites();
          await unwrap(commands.installUpdate(version));
          set({ installing: "installing" });
          flushPersistedWrites();
          log.info("updater", "installed; relaunching");
          await relaunch();
        } catch (e) {
          log.error("updater", `installing ${version} failed`, e);
          set({ installing: null });
        }
      },

      setChannel: async (channel) => {
        if (get().installing) return;
        await unwrap(commands.setReleaseChannel(channel));
        generation += 1;
        toastedVersion = null;
        set({ channel, pendingVersion: null, packages: null, lastChecked: null });
      },

      dismissUpdate: () => {
        const v = get().pendingVersion;
        if (v) set({ dismissedVersion: v });
      },
    }),
    {
      name: "hyprlayer:updates",
      version: 1,
      partialize: (s) => ({ dismissedVersion: s.dismissedVersion, lastChecked: s.lastChecked }),
    },
  ),
);

export function showUpdateToast(): void {
  const { pendingVersion, changelog, install, dismissUpdate } = useUpdate.getState();
  if (!pendingVersion) return;
  const entry = changelog?.find((e) => e.version === pendingVersion);
  const summary = entry?.summary;
  const fallback = CAN_SELF_INSTALL
    ? `Hyprlayer v${pendingVersion} is ready to install.`
    : `Hyprlayer v${pendingVersion} is out. Update it with your package manager.`;
  const message = summary
    ? `v${pendingVersion}: ${summary}${CAN_SELF_INSTALL ? "" : " Update it with your package manager."}`
    : fallback;
  useToast.getState().show("Update available", message, {
      tone: "ok",
      action: CAN_SELF_INSTALL
        ? { label: "Restart to update", busyLabel: "Updating…", onClick: () => install() }
        : undefined,
      onDismiss: dismissUpdate,
      link: entry ? { label: "What’s new", onClick: () => openSettings("general") } : undefined,
    },
  );
}
