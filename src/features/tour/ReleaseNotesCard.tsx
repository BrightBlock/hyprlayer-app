import { useId, type KeyboardEvent } from "react";

import { Icon } from "@/components/Icon";
import { STATUS_BAR_HEIGHT } from "@/lib/layout";
import { dismissReleaseNotes, useReleaseNotesStore } from "./releaseNotes";
import { activeTour, useTourStore } from "./tourStore";

/** The tour card's corner; it waits while that card or a tour step is up. */
export function ReleaseNotesCard() {
  const entry = useReleaseNotesStore((s) => s.open);
  const tourBusy = useTourStore((s) => s.cardOpen || activeTour(s) !== null);
  const titleId = useId();
  if (!entry || tourBusy) return null;

  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (e.key !== "Escape") return;
    e.preventDefault();
    e.stopPropagation();
    dismissReleaseNotes();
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
          aria-label="Dismiss release notes"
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
        <ul className="max-h-[40vh] overflow-y-auto pr-3 pb-1 pl-4">
          {entry.notes.map((note, i) => (
            <li key={i} className="border-t border-edge-2 py-2 text-meta text-ink-2">
              {note}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
