import { create } from "zustand";
import { persist } from "zustand/middleware";

import type { ReleaseNotes } from "@/lib/bindings";
import { debouncedJSONStorage, flushPersistedWrites } from "@/lib/persistedStorage";
import { compareVersions } from "@/lib/version";

export const RELEASE_NOTES_STORE_KEY = "hyprlayer:release-notes";

type Persisted = { seenVersion: string | null };
type State = Persisted & { open: ReleaseNotes | null };

export const useReleaseNotesStore = create<State>()(
  persist((): State => ({ seenVersion: null, open: null }), {
    name: RELEASE_NOTES_STORE_KEY,
    version: 1,
    storage: debouncedJSONStorage<Persisted>(),
    partialize: ({ seenVersion }): Persisted => ({ seenVersion }),
  }),
);

export function settleReleaseNotes(version: string): void {
  useReleaseNotesStore.setState({ open: null, seenVersion: version });
  flushPersistedWrites();
}

/** Records a version as seen without closing the tour's card; never moves backwards. */
export function markReleaseNotesSeen(version: string): void {
  const { seenVersion } = useReleaseNotesStore.getState();
  if (seenVersion !== null && compareVersions(version, seenVersion) <= 0) return;
  useReleaseNotesStore.setState({ seenVersion: version });
  flushPersistedWrites();
}
