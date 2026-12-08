import { create } from "zustand";
import { persist } from "zustand/middleware";

import type { ReleaseNotes } from "@/lib/bindings";
import { debouncedJSONStorage, flushPersistedWrites } from "@/lib/persistedStorage";
import { compareVersions } from "@/lib/version";

export const RELEASE_NOTES_STORE_KEY = "hyprlayer:release-notes";

type Persisted = { seenVersion: string | null };
/** `reveal`: See all changes shows that version in Settings on its next visit even though it is seen.
 *  `dismissed`: the card was closed, so Settings doesn't list that version again this launch. */
type State = Persisted & { open: ReleaseNotes | null; reveal: string | null; dismissed: string | null };

export const useReleaseNotesStore = create<State>()(
  persist((): State => ({ seenVersion: null, open: null, reveal: null, dismissed: null }), {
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

function unseen(version: string, seenVersion: string | null): boolean {
  return seenVersion === null || compareVersions(version, seenVersion) > 0;
}

export function releaseNotesInSettings(version: string): boolean {
  const { seenVersion, reveal } = useReleaseNotesStore.getState();
  return reveal === version || unseen(version, seenVersion);
}

/** A Settings visit counts as seeing `version`; it never moves the seen version back or closes the card. */
export function markReleaseNotesSeen(version: string): void {
  const { seenVersion } = useReleaseNotesStore.getState();
  if (!unseen(version, seenVersion)) {
    useReleaseNotesStore.setState({ reveal: null });
    return;
  }
  useReleaseNotesStore.setState({ seenVersion: version, reveal: null });
  flushPersistedWrites();
}
