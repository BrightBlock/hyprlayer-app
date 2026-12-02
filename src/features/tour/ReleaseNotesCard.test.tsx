// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { ReleaseNotesCard } from "./ReleaseNotesCard";
import { decideReleaseNotes, notesToShow, useReleaseNotesStore } from "./releaseNotes";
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
  it("lists the version's summary and notes, and dismissing settles the version", () => {
    act(() => decideReleaseNotes({ entry: ENTRY, storedBefore: true }));
    render(<ReleaseNotesCard />);
    expect(screen.getByRole("region", { name: "Update notices say what changed." })).toBeTruthy();
    expect(screen.getByText("What’s new in v0.9.3")).toBeTruthy();
    expect(screen.getByText("Linux finds updates again.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss release notes" }));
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

  it("a fresh install records its version without opening", () => {
    act(() => decideReleaseNotes({ entry: ENTRY, storedBefore: false }));
    render(<ReleaseNotesCard />);
    expect(screen.queryByRole("region")).toBeNull();
    expect(useReleaseNotesStore.getState().seenVersion).toBe("0.9.3");
  });
});
