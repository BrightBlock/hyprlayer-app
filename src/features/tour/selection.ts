import { STEPS, type TourPath, type TourStep } from "./steps";
import type { TourStatus } from "./tourStore";

/** Numeric dotted compare; a pre-release or build suffix is ignored. */
export function compareVersions(a: string, b: string): number {
  const parts = (v: string) => v.split(/[-+]/)[0].split(".").map((n) => Number.parseInt(n, 10) || 0);
  const x = parts(a);
  const y = parts(b);
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    const d = (x[i] ?? 0) - (y[i] ?? 0);
    if (d !== 0) return Math.sign(d);
  }
  return 0;
}

export function maxVersion(versions: readonly string[]): string | null {
  return versions.reduce<string | null>((m, v) => (m === null || compareVersions(v, m) > 0 ? v : m), null);
}

export function pathSteps(path: TourPath, steps: readonly TourStep[] = STEPS): TourStep[] {
  return steps.filter((s) => s.path === path);
}

/**
 * What's new since `lastSeen`: steps that shipped after it, minus features already seen. The build's own
 * steps are by definition in this build, so there is no upper bound on `since`.
 */
export function whatsNewSteps(
  lastSeen: string,
  seen: readonly string[],
  steps: readonly TourStep[] = STEPS,
): TourStep[] {
  return pathSteps("whatsNew", steps).filter(
    (s) => compareVersions(s.since, lastSeen) > 0 && !seen.includes(s.feature),
  );
}

/** A new install with no projects owes first run; what's new is the release notes card. */
export function owesFirstRun({ stored, hasProjects }: { stored: boolean; hasProjects: boolean }): boolean {
  return !stored && !hasProjects;
}

/** An owed first run starts once a project exists, unless Help already ran the tour. */
export function startsOwedFirstRun({
  owed,
  hasProjects,
  status,
}: {
  owed: boolean;
  hasProjects: boolean;
  status: TourStatus;
}): boolean {
  return owed && hasProjects && status === "new";
}

/** The version a finished what's-new run records, so the same steps don't come back on the next launch. */
export function seenThrough(current: string, shown: readonly TourStep[]): string {
  return maxVersion([current, ...shown.map((s) => s.since)]) ?? current;
}
