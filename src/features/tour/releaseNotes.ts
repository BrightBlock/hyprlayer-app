import type { ReleaseNotes } from "@/lib/bindings";
import { bundledReleaseNotes } from "@/lib/releaseNotes";
import { RELEASE_NOTES_STORE_KEY, settleReleaseNotes, useReleaseNotesStore } from "@/lib/releaseNotesSeen";
import { compareVersions } from "@/lib/version";
import { TOUR_STORE_KEY } from "./tourStore";

function hasKey(key: string): boolean {
  try {
    return typeof localStorage !== "undefined" && localStorage.getItem(key) !== null;
  } catch {
    return false;
  }
}

/** Read at module load, before any store writes: an earlier launch left one of these. */
export const STORED_AT_LAUNCH = [TOUR_STORE_KEY, "hyprlayer:updates", RELEASE_NOTES_STORE_KEY].some(hasKey);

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
  else if (entry && seenVersion === null) settleReleaseNotes(entry.version);
}

export function seeAllReleaseNotes(): void {
  const open = useReleaseNotesStore.getState().open;
  if (!open) return;
  settleReleaseNotes(open.version);
  useReleaseNotesStore.setState({ reveal: open.version });
}

export function dismissReleaseNotes(): void {
  const open = useReleaseNotesStore.getState().open;
  if (!open) return;
  settleReleaseNotes(open.version);
  useReleaseNotesStore.setState({ dismissed: open.version });
}
