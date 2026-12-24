interface Vars {
  working: boolean;
  live: boolean;
  turn: number;
  halted: number;
  hpc: string;
  wlive: boolean;
  pending: number[];
  q: Record<string, unknown>;
}

export const title = "A child's turn ends and the notices its spawner reads";

export const state = (v: Vars) => {
  if (!v.live) return "Child stopped";
  const child = v.working ? "Child working" : "Child idle";
  const mark = v.halted !== 0 ? ", halt mark set" : "";
  const halting = v.hpc !== "none" ? ", spawner halting" : "";
  return `${child}${mark}${halting}`;
};

export const group = (v: Vars) => (v.halted !== 0 && !v.working && v.hpc === "none" ? "stale" : "ok");

export const colors = { ok: "blue", stale: "orange" };

const labels: Record<string, string> = {
  StartTurn: "a message starts a turn",
  SelfStart: "the child's background work lands and starts a turn by itself",
  SelfOpen: "that turn's first row opens it",
  SelfEmpty: "that turn ends with nothing to show",
  SelfEnd: "that turn ends unseen (the old code)",
  EndTurn: "the turn ends",
  IdleCommit: "a change is saved while idle",
  HaltBegin: "the spawner (or the Lead) kills, stops or interrupts it",
  HaltStamp: "the halt mark is set",
  HaltAct: "the kill or interrupt reaches the child",
  HaltSettle: "the interrupted turn settles",
  HaltSend: "the interrupting message is sent",
  WaitStart: "the spawner waits on the child",
  WaitReturn: "the wait returns the child idle",
  GraceEnds: "what the wait handed over is forgotten (the old code)",
  Prune: "the ended child's record is dropped",
  WorkerStep: "the notice worker reads an event",
  Lag: "the notice worker falls behind and resyncs",
  Deliver: "a notice reaches the spawner",
  Restart: "the server restarts",
  FollowupSees: "the server sees the first turn end and decides on its follow-up",
  FollowupSend: "the server hands the follow-up (ship's /describe_pr) to the harness",
  FollowupOpen: "the follow-up's turn opens",
  FollowupSettle: "the follow-up's send settles",
  Done: "everything settles",
};

export const step = (action: string) => labels[action] ?? action;
