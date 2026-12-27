interface Vars {
  working: boolean;
  live: boolean;
  turn: number;
  halted: number;
  hpc: string;
  wlive: boolean;
  pending: number[];
  sending: number;
  kept: number[];
  q: Record<string, unknown>;
}

export const title = "A child's turn ends and the notices its spawner reads";

export const state = (v: Vars) => {
  if (!v.live) return "Child stopped";
  const child = v.working ? "Child working" : "Child idle";
  const mark = v.halted !== 0 ? ", halt mark set" : "";
  const halting = v.hpc !== "none" ? ", spawner halting" : "";
  const sending = v.sending !== 0 ? ", a notice being sent" : "";
  const kept = v.kept.length > 0 ? ", a notice kept for the spawner" : "";
  return `${child}${mark}${halting}${sending}${kept}`;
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
  SendNow: "the person sends the child a message now",
  CutShort: "the turn stops for that message, and the child still counts as working",
  GapExpires: "the message starts no turn, so the stopped one was the end",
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
  SendStart: "a notice comes due and its send to the spawner begins, unless it was heard already",
  SendOk: "the notice reaches the spawner",
  SendFail: "the send fails, and the notice is kept or dropped",
  Relaunch: "the spawner launches again and reads what was kept for it",
  Restart: "the server restarts",
  FollowupSees: "the server sees the first turn end and decides on its follow-up",
  FollowupSend: "the server hands the follow-up (ship's /describe_pr) to the harness",
  FollowupOpen: "the follow-up's turn opens",
  FollowupSettle: "the follow-up's send settles",
  Done: "everything settles",
};

export const step = (action: string) => labels[action] ?? action;
