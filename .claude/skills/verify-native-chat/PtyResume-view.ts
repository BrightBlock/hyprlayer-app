interface Vars {
  procs: number;
  dying: boolean;
  row: string;
  exited: boolean;
  working: boolean;
  tasks: boolean;
  resumes: number;
  archived: boolean;
  lock: string;
}

export const title = "Resuming a PTY agent after server restarts";

export const state = (v: Vars) => {
  const live = v.procs === 0 ? "no process" : v.procs === 1 ? "one process" : `${v.procs} processes`;
  const kept = v.working ? "stored mid-turn" : v.tasks ? "stored waiting on background tasks" : "stored idle";
  const row = v.row === "stored" ? (v.exited ? `${kept}, marked exited` : kept) : "no row";
  const lock = v.lock === "none" ? "" : `, ${v.lock} holds the lock`;
  const held = v.dying ? ", an ended codex still holds the conversation" : "";
  const ws = v.archived ? ", workstream archived" : "";
  return `${live}${held}, ${row}, ${v.resumes} resumes${lock}${ws}`;
};

export const group = (v: Vars) => (v.archived ? "archived" : "active");

export const colors = { active: "blue", archived: "orange" };

const labels: Record<string, string> = {
  StartTurn: "the agent starts a turn",
  FinishTurn: "the agent finishes its turn",
  TaskStart: "the turn starts a background task",
  TaskDone: "the background task stops",
  ExitsOnItsOwn: "the agent exits while the server runs, and its row is marked exited",
  Dies: "the ended codex exits and lets go of the conversation",
  Restart: "the server restarts",
  PassCheck: "the startup pass looks at the row",
  PassLock: "the startup pass takes the terminal's lock",
  PassRecheck: "the startup pass checks again under the lock, leaving down a row marked exited",
  PassLaunch: "the startup pass brings it back in place (an idle one with no first turn)",
  MsgWant: "its spawner messages the exited agent",
  MsgLock: "the message takes the terminal's lock",
  MsgRecheck: "the message checks again under the lock",
  MsgLaunch: "the message resumes it in place",
  DeskWant: "a desktop relaunches the conversation",
  DeskLock: "the desktop's launch takes the terminal's lock",
  DeskEnd: "the desktop's launch ends the stored agent",
  DeskLaunch: "the desktop launches its own agent",
  UserWant: "you press Restart",
  UserLock: "the Restart takes the terminal's lock",
  UserCheck: "the Restart checks the row under the lock",
  UserEnd: "the Restart ends the running agent",
  UserLaunch: "the Restart relaunches it in place",
  Close: "you close the tab",
  Archive: "you archive the workstream, which stops its agents and drops their rows",
};

export const step = (action: string) => labels[action] ?? action;
