// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { registerAppNav } from "@/lib/appNav";
import { useToast } from "@/lib/toast";
import { useUpdate } from "@/lib/updater";
import { ReleaseNotesCard } from "./ReleaseNotesCard";
import { useReleaseNotesStore } from "@/lib/releaseNotesSeen";
import { decideReleaseNotes, notesToShow } from "./releaseNotes";
import { openWhatsNewCard, useTourStore } from "./tourStore";

const ENTRY = {
  version: "0.9.3",
  date: "2026-12-02",
  summary: "Update notices say what changed.",
  notes: ["Settings lists every note.", "Linux finds updates again."],
};

beforeEach(() => {
  useTourStore.setState(useTourStore.getInitialState(), true);
  useReleaseNotesStore.setState(useReleaseNotesStore.getInitialState(), true);
  useUpdate.setState({ pendingVersion: null });
  useToast.setState({ visible: false });
});

afterEach(cleanup);

describe("notesToShow", () => {
  it("stays quiet on a fresh install", () => {
    expect(notesToShow({ entry: ENTRY, seen: null, storedBefore: false })).toBeNull();
  });

  it("shows on the upgrade that first ships it, which has stored state but no seen version", () => {
    expect(notesToShow({ entry: ENTRY, seen: null, storedBefore: true })).toBe(ENTRY);
  });

  it("shows once per version", () => {
    expect(notesToShow({ entry: ENTRY, seen: "0.9.2", storedBefore: true })).toBe(ENTRY);
    expect(notesToShow({ entry: ENTRY, seen: "0.9.3", storedBefore: true })).toBeNull();
  });

  it("has nothing to show for a build without its own entry", () => {
    expect(notesToShow({ entry: null, seen: "0.9.2", storedBefore: true })).toBeNull();
    expect(notesToShow({ entry: { ...ENTRY, summary: "", notes: [] }, seen: "0.9.2", storedBefore: true })).toBeNull();
  });
});

describe("ReleaseNotesCard", () => {
  it("lists the summary and at most three notes, and dismissing settles the version", () => {
    const long = { ...ENTRY, notes: [...ENTRY.notes, "Third.", "Fourth."] };
    act(() => decideReleaseNotes({ entry: long, storedBefore: true }));
    render(<ReleaseNotesCard />);
    expect(screen.getByRole("region", { name: "Update notices say what changed." })).toBeTruthy();
    expect(screen.getByText("What’s new in v0.9.3")).toBeTruthy();
    expect(screen.getAllByRole("listitem").map((li) => li.lastElementChild?.textContent)).toEqual([
      "Settings lists every note.",
      "Linux finds updates again.",
      "Third.",
    ]);
    fireEvent.click(screen.getByRole("button", { name: "Dismiss what’s new" }));
    expect(screen.queryByRole("region")).toBeNull();
    expect(useReleaseNotesStore.getState().seenVersion).toBe("0.9.3");
  });

  it("waits while the tour's what's-new card is open", () => {
    act(() => {
      decideReleaseNotes({ entry: ENTRY, storedBefore: true });
      openWhatsNewCard();
    });
    render(<ReleaseNotesCard />);
    expect(screen.queryByRole("region")).toBeNull();
    act(() => useTourStore.setState({ cardOpen: false }));
    expect(screen.getByRole("region")).toBeTruthy();
  });

  it("waits while a toast is up", () => {
    act(() => {
      decideReleaseNotes({ entry: ENTRY, storedBefore: true });
      useToast.getState().show("Update available", "v0.9.4");
    });
    render(<ReleaseNotesCard />);
    expect(screen.queryByRole("region")).toBeNull();
    act(() => useToast.getState().hide());
    expect(screen.getByRole("region")).toBeTruthy();
  });

  it("waits until a pending update is installed", () => {
    act(() => {
      decideReleaseNotes({ entry: ENTRY, storedBefore: true });
      useUpdate.setState({ pendingVersion: "0.9.4" });
    });
    render(<ReleaseNotesCard />);
    expect(screen.queryByRole("region")).toBeNull();
    expect(useReleaseNotesStore.getState().seenVersion).toBeNull();
  });

  it("has no See all changes when every note fits", () => {
    act(() => decideReleaseNotes({ entry: ENTRY, storedBefore: true }));
    render(<ReleaseNotesCard />);
    expect(screen.queryByRole("button", { name: "See all changes" })).toBeNull();
  });

  it("See all changes opens the Updates card in settings and settles the version", () => {
    const opened: string[] = [];
    registerAppNav({ openSettings: (section: string) => opened.push(section) } as never);
    act(() => decideReleaseNotes({ entry: { ...ENTRY, notes: ["1", "2", "3", "4"] }, storedBefore: true }));
    render(<ReleaseNotesCard />);
    fireEvent.click(screen.getByRole("button", { name: "See all changes" }));
    expect(opened).toEqual(["general"]);
    expect(useReleaseNotesStore.getState().seenVersion).toBe("0.9.3");
  });

  it("a fresh install records its version without opening", () => {
    act(() => decideReleaseNotes({ entry: ENTRY, storedBefore: false }));
    render(<ReleaseNotesCard />);
    expect(screen.queryByRole("region")).toBeNull();
    expect(useReleaseNotesStore.getState().seenVersion).toBe("0.9.3");
  });
});
