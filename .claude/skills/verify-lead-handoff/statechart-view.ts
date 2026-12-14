interface Vars {
  rows: number;
  harness: Record<number, string>;
  archived: Record<number, boolean>;
  pstopped: Record<number, boolean>;
  live: Record<number, boolean>;
  holder: Record<number, number>;
  recs: [number, number][];
  setting: string;
  pc: string;
  lastEngine: string;
}

export const title = "Who sits as a project's Lead, and who holds what it started";

const rowsOf = (v: Vars) => Array.from({ length: v.rows }, (_, i) => i + 1);

const replaced = (v: Vars, r: number) => v.pstopped[r] && v.recs.some(([from]) => from === r);

const seat = (v: Vars) => {
  const open = rowsOf(v).filter((r) => !v.archived[r] && !replaced(v, r));
  return open.length ? Math.max(...open) : 0;
};

const lead = (v: Vars, r: number) => `the ${v.harness[r]} Lead${v.rows > 1 ? ` #${r}` : ""}`;

export const state = (v: Vars) => {
  const s = seat(v);
  const running = rowsOf(v).filter((r) => v.live[r]);
  const phase: Record<string, string> = {
    idle: "",
    prepared: ", a new Lead row is in",
    stopped: ", the old Lead is marked stopped",
    launching: ", the new Lead is starting",
    failed: ", the new Lead failed and is archived",
    personSend: ", a person resumed a Lead to send to it",
    redirect: ", the resumed Lead is marked stopped and the message goes to the one that sits",
  };
  const seated = s ? `${lead(v, s)} sits` : "No Lead sits";
  const runs = running.length ? `, ${running.map((r) => lead(v, r)).join(" and ")} running` : "";
  const kids = Object.values(v.holder).filter((h) => h !== 0);
  const held = kids.some((h) => h !== s) ? ", its agents held by another row" : "";
  return `${seated} (setting ${v.setting})${runs}${held}${phase[v.pc] ?? v.pc}`;
};

export const group = (v: Vars) =>
  v.pc !== "idle" ? "busy" : rowsOf(v).filter((r) => v.live[r]).length > 1 ? "split" : "settled";

export const colors = { settled: "teal", busy: "orange", split: "pink" };

const labels: Record<string, string> = {
  MessageLead: "you message the project's Lead",
  PersonResumes: "you reopen a Lead's chat to send to it",
  RestartLead: "you restart the Lead that sits",
  PersonSends: "the server takes your send",
  Redirect: "your message goes to the Lead that sits (it may fail)",
  MarkPrevStopped: "the old Lead is marked stopped",
  MoveHoldings: "its agents and worktrees move to the new Lead",
  Launched: "the new Lead starts and the old one is stopped",
  LaunchFailed: "the new Lead fails to start",
  TakeBack: "the old Lead takes its agents back",
  Crash: "the server stops",
  RestartWake: "a restart wake resumes a Lead",
  ChangeSetting: "you change the Lead engine",
  LeadExits: "a Lead exits",
  PersonStops: "you stop a Lead",
  Archive: "you archive a Lead",
  LeadSpawns: "a Lead starts an agent",
  ChildReports: "an agent reports and revives its Lead",
};

export const step = (action: string) => labels[action] ?? action;
