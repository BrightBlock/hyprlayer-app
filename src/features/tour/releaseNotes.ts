import { create } from "zustand";
import { persist } from "zustand/middleware";

import type { ReleaseNotes } from "@/lib/bindings";
import { debouncedJSONStorage, flushPersistedWrites } from "@/lib/persistedStorage";
import { compareVersions } from "./selection";
import { TOUR_STORE_KEY } from "./tourStore";

const STORE_KEY = "hyprlayer:release-notes";

type Persisted = { seenVersion: string | null };
type State = Persisted & { open: ReleaseNotes | null };

export const useReleaseNotesStore = create<State>()(
  persist((): State => ({ seenVersion: null, open: null }), {
    name: STORE_KEY,
    version: 1,
    storage: debouncedJSONStorage<Persisted>(),
    partialize: ({ seenVersion }): Persisted => ({ seenVersion }),
  }),
);

function hasKey(key: string): boolean {
  try {
    return typeof localStorage !== "undefined" && localStorage.getItem(key) !== null;
  } catch {
    return false;
  }
}

/** Read at module load, before any store writes: an earlier launch left one of these. */
export const STORED_AT_LAUNCH = [TOUR_STORE_KEY, "hyprlayer:updates", STORE_KEY].some(hasKey);

export function bundledReleaseNotes(): ReleaseNotes | null {
  const raw = typeof __RELEASE_NOTES__ === "undefined" ? null : __RELEASE_NOTES__;
  return raw
    ? { version: raw.version, date: raw.date ?? "", summary: raw.summary ?? "", notes: raw.notes ?? [] }
    : null;
}

/** The update that first ships this has no seen version, so stored state from an earlier launch means an upgrade. */
export function notesToShow({
  entry,
  seen,
  storedBefore,
}: {
  entry: ReleaseNotes | null;
  seen: string | null;
  storedBefore: boolean;
}): ReleaseNotes | null {
  if (!entry || (!entry.summary && !entry.notes.length)) return null;
  if (seen === null) return storedBefore ? entry : null;
  return compareVersions(entry.version, seen) > 0 ? entry : null;
}

/** Once per launch: opens the card, or records a fresh install's version so it never does. */
export function decideReleaseNotes({
  entry = bundledReleaseNotes(),
  storedBefore = STORED_AT_LAUNCH,
}: { entry?: ReleaseNotes | null; storedBefore?: boolean } = {}): void {
  const { seenVersion } = useReleaseNotesStore.getState();
  const shown = notesToShow({ entry, seen: seenVersion, storedBefore });
  if (shown) useReleaseNotesStore.setState({ open: shown });
  else if (entry && seenVersion === null) settle(entry.version);
}

function settle(version: string): void {
  useReleaseNotesStore.setState({ open: null, seenVersion: version });
  flushPersistedWrites();
}

export function dismissReleaseNotes(): void {
  const open = useReleaseNotesStore.getState().open;
  if (open) settle(open.version);
}
