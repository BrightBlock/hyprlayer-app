import { describe, expect, it } from "vitest";

import { compareVersions } from "@/lib/version";
import { owesFirstRun, pathSteps, seenThrough, startsOwedFirstRun, whatsNewSteps } from "./selection";
import { PRE_TOUR_VERSION, STEPS, type TourStep } from "./steps";

const step = (id: string, since: string, feature = id): TourStep => ({
  id,
  path: "whatsNew",
  feature,
  since,
  anchor: "lead.dock",
  side: "top",
  reveal: "none",
  needs: [],
  title: id,
  body: id,
});

describe("compareVersions", () => {
  it("orders numerically, not as strings", () => {
    expect(compareVersions("0.8.10", "0.8.9")).toBe(1);
    expect(compareVersions("0.9.0", "0.10.0")).toBe(-1);
    expect(compareVersions("1.0", "1.0.0")).toBe(0);
    expect(compareVersions("0.8.25-beta.1", "0.8.25")).toBe(0);
  });
});

describe("whatsNewSteps", () => {
  const steps = [step("a", "0.8.25"), step("b", "0.9.0"), step("c", "0.8.20")];

  it("keeps only steps newer than the last seen version", () => {
    expect(whatsNewSteps("0.8.24", [], steps).map((s) => s.id)).toEqual(["a", "b"]);
    expect(whatsNewSteps("0.8.25", [], steps).map((s) => s.id)).toEqual(["b"]);
    expect(whatsNewSteps("0.9.0", [], steps)).toEqual([]);
  });

  it("drops features the user has already seen, so the first-run tour isn't repeated", () => {
    expect(whatsNewSteps("0.8.24", ["a"], steps).map((s) => s.id)).toEqual(["b"]);
  });

  it("never offers a first-run step", () => {
    const shipped = whatsNewSteps(PRE_TOUR_VERSION, []);
    expect(shipped.length).toBeGreaterThan(0);
    expect(shipped.every((s) => s.path === "whatsNew")).toBe(true);
  });
});

describe("first run", () => {
  it("is owed to a new install with no projects", () => {
    expect(owesFirstRun({ stored: false, hasProjects: false })).toBe(true);
  });

  it("isn't owed to an upgrade, or an install with projects", () => {
    expect(owesFirstRun({ stored: true, hasProjects: false })).toBe(false);
    expect(owesFirstRun({ stored: false, hasProjects: true })).toBe(false);
  });

  it("starts only once a project exists, and not after Help ran it", () => {
    expect(startsOwedFirstRun({ owed: true, hasProjects: false, status: "new" })).toBe(false);
    expect(startsOwedFirstRun({ owed: true, hasProjects: true, status: "new" })).toBe(true);
    expect(startsOwedFirstRun({ owed: true, hasProjects: true, status: "skipped" })).toBe(false);
    expect(startsOwedFirstRun({ owed: false, hasProjects: true, status: "new" })).toBe(false);
  });
});

describe("steps", () => {
  it("keeps each path to the length the design sets", () => {
    expect(pathSteps("firstRun")).toHaveLength(9);
    expect(pathSteps("whatsNew")).toHaveLength(3);
  });

  it("introduces the Lead before any coach mark, then opens it before talking to it", () => {
    const ids = pathSteps("firstRun").map((s) => s.id);
    expect(ids.slice(0, 2)).toEqual(["fr.intro", "fr.how"]);
    expect(pathSteps("firstRun").slice(0, 2).every((s) => s.anchor === null)).toBe(true);
    expect(pathSteps("firstRun").slice(2).every((s) => s.anchor !== null)).toBe(true);
    expect(ids.indexOf("fr.open")).toBeLessThan(ids.indexOf("fr.prompt"));
    expect(ids.indexOf("fr.prompt")).toBeLessThan(ids.indexOf("fr.expand"));
    expect(ids.indexOf("fr.expand")).toBeLessThan(ids.indexOf("fr.stats"));
  });

  it("names the Open Lead Engineer shortcut where it teaches opening the Lead", () => {
    expect(STEPS.find((s) => s.id === "fr.open")?.body).toContain("{chord:lead.open}");
  });

  it("gives every step a unique id and a TRY IT a waiting and a done line", () => {
    expect(new Set(STEPS.map((s) => s.id)).size).toBe(STEPS.length);
    for (const s of STEPS) if (s.tryIt) expect(s.tryIt.waiting && s.tryIt.done).toBeTruthy();
  });

  it("asks the first task to read only and archive its workstream", () => {
    const prompt = STEPS.find((s) => s.id === "fr.prompt")?.tryIt?.prompt ?? "";
    expect(prompt).toMatch(/Read only: no edits, commits or PRs\./);
    expect(prompt).toMatch(/Archive its workstream/);
  });
});

describe("seenThrough", () => {
  it("records the newest of the app version and the shown steps", () => {
    expect(seenThrough("0.8.24", [step("a", "0.8.25")])).toBe("0.8.25");
    expect(seenThrough("0.9.1", [step("a", "0.8.25")])).toBe("0.9.1");
  });
});
