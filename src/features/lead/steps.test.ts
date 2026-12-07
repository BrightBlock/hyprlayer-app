import { describe, expect, it } from "vitest";

import type { ActiveSessionView, ObservedPr, Session, WorkstreamView } from "@/lib/bindings";
import type { StageKey } from "@/lib/domain/stages";
import { reachedStep } from "./steps";

const WS = "ws-b";

function view(stage: StageKey, pr: ObservedPr["state"] | null, ahead = 1): WorkstreamView {
  return {
    item: {
      id: WS,
      projectPath: "/repo",
      title: "Stack",
      slug: "stack",
      branch: "feature/stack",
      worktreePath: "/wt/stack",
      baseBranch: "main",
      worktreeMode: "isolated",
      stage,
      status: "active",
      prNumber: null,
      observedPr: pr ? ({ number: 7, state: pr } as ObservedPr) : null,
      createdAt: 1,
      updatedAt: 2,
      archivedAt: null,
    },
    git: {
      exists: true,
      branch: "feature/stack",
      dirty: 0,
      additions: 0,
      deletions: 0,
      untracked: 0,
      base: { ahead, behind: 0 },
      upstream: null,
      unpushed: 0,
      thoughts: "ok",
      unreadable: null,
    },
    seed: null,
  };
}

const session = (stage: StageKey, working: boolean, workstreamId = WS): ActiveSessionView => ({
  session: { id: `${stage}-${workstreamId}`, workstreamId, stage, state: "running", working } as Session,
  workstreamTitle: "Stack",
  projectPath: "/repo",
  backgroundPending: false,
});

const PLAN = 0;
const BUILD = 1;
const VALIDATE = 2;
const MERGED = 4;

describe("reachedStep", () => {
  it.each<[string, WorkstreamView, ActiveSessionView[], number]>([
    ["an open PR with a general session building", view("general", "open"), [session("general", true)], BUILD],
    ["an open PR with nothing working", view("general", "open"), [session("general", false)], BUILD],
    ["an open PR while a validate session works", view("general", "open"), [session("validate", true)], VALIDATE],
    ["a validate session that has finished", view("general", "open"), [session("validate", false)], BUILD],
    ["a validate session beside a builder", view("general", null), [session("general", true), session("validate", true)], VALIDATE],
    ["another workstream's validator", view("general", "open"), [session("validate", true, "ws-a")], BUILD],
    ["a merged PR, even with a session working", view("general", "merged"), [session("general", true)], MERGED],
    ["an idle workstream at the validate stage", view("validate", null), [], VALIDATE],
    ["an idle implement workstream", view("implement", null), [], BUILD],
    ["an untouched general workstream", view("general", null, 0), [], PLAN],
    ["an untouched workstream whose session works", view("general", null, 0), [session("general", true)], BUILD],
  ])("%s", (_, v, sessions, step) => {
    expect(reachedStep(v, sessions)).toBe(step);
  });
});
