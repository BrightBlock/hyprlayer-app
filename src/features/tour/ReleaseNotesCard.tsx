import { useId, type KeyboardEvent } from "react";

import { Icon } from "@/components/Icon";
import { openSettings } from "@/lib/appNav";
import { STATUS_BAR_HEIGHT } from "@/lib/layout";
import { useToast } from "@/lib/toast";
import { useUpdate } from "@/lib/updater";
import { useReleaseNotesStore } from "@/lib/releaseNotesSeen";
import { dismissReleaseNotes, seeAllReleaseNotes } from "./releaseNotes";
import { activeTour, useTourStore } from "./tourStore";

const SHOWN_NOTES = 3;

/** After an update, once. A pending update, a toast or the tour holds it back. */
export function ReleaseNotesCard() {
  const entry = useReleaseNotesStore((s) => s.open);
  const updatePending = useUpdate((s) => s.pendingVersion !== null);
  const toastUp = useToast((s) => s.visible);
  const tourBusy = useTourStore((s) => s.cardOpen || activeTour(s) !== null);
  const titleId = useId();
  if (!entry || updatePending || toastUp || tourBusy) return null;

  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (e.key !== "Escape") return;
    e.preventDefault();
    e.stopPropagation();
    dismissReleaseNotes();
  };
  const seeAll = () => {
    seeAllReleaseNotes();
    openSettings("general");
  };

  return (
    <section
      role="region"
      aria-labelledby={titleId}
      onKeyDown={onKeyDown}
      className="tour-in fixed right-4 z-40 w-[392px] rounded-card border border-edge bg-panel shadow-pop"
      style={{ bottom: STATUS_BAR_HEIGHT + 12 }}
    >
      <p className="sr-only" role="status" aria-live="polite">
        What’s new is open in the bottom right.
      </p>
      <div className="flex items-center gap-2 pt-3 pr-2 pl-4">
        <span className="text-label text-ink-dim uppercase">What’s new in v{entry.version}</span>
        <span className="flex-1" />
        <button
          type="button"
          aria-label="Dismiss what’s new"
          title="Dismiss (Esc)"
          onClick={dismissReleaseNotes}
          className="flex h-6 w-6 items-center justify-center rounded-control text-ink-dim hover:bg-edge/50 hover:text-ink focus-visible:bg-edge/50 focus-visible:text-ink focus:outline-none"
        >
          <Icon name="close" size="xs" />
        </button>
      </div>
      <div className="flex items-start gap-2.5 px-4 pt-2 pb-3">
        <span className="flex h-7 w-7 shrink-0 items-center justify-center rounded-full border border-ink text-ink">
          <Icon name="update" size="sm" />
        </span>
        <h2 id={titleId} className="pt-0.5 text-h3 text-ink">
          {entry.summary || `Hyprlayer ${entry.version}`}
        </h2>
      </div>
      {entry.notes.length > 0 && (
        <ul className="pr-3 pb-1 pl-4">
          {entry.notes.slice(0, SHOWN_NOTES).map((note, i) => (
            <li key={i} className="flex gap-2 border-t border-edge-2 py-2 text-meta text-ink-2">
              <span aria-hidden className="shrink-0 text-ink-dim">
                •
              </span>
              <span className="min-w-0">{note}</span>
            </li>
          ))}
        </ul>
      )}
      {entry.notes.length > SHOWN_NOTES && (
        <div className="flex items-center pr-3 pb-3 pl-2">
          <button
            type="button"
            onClick={seeAll}
            className="h-7 rounded-control px-2 text-ui text-ink-dim hover:bg-edge/50 hover:text-ink focus-visible:bg-edge/50 focus:outline-none"
          >
            See all changes
          </button>
        </div>
      )}
    </section>
  );
}
