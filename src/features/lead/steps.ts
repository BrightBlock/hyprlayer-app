import type { ActiveSessionView, WorkstreamView } from "@/lib/bindings";
import type { StageKey } from "@/lib/domain/stages";
import { pipelineColumnOf } from "@/features/board/pipeline";

export const STEPS = ["plan", "build", "validate", "merged"];

const REVIEW_STAGES: ReadonlySet<StageKey> = new Set(["validate", "commit", "ship", "revise"]);

/** A working session names the step; an open PR alone is still build. */
export function reachedStep(view: WorkstreamView, sessions: readonly ActiveSessionView[]): number {
  const working = sessions
    .filter((a) => a.session.workstreamId === view.item.id && a.session.working)
    .map((a) => a.session.stage);
  const column = pipelineColumnOf(view, false);
  if (column === "merged") return STEPS.length;
  if (working.includes("validate")) return 2;
  if (working.length > 0) return 1;
  if (column === "review") return REVIEW_STAGES.has(view.item.stage) ? 2 : 1;
  return column === "implementing" ? 1 : 0;
}
