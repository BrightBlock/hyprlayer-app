interface Vars {
  cur: string;
  alive: string[];
  arrived: string[];
  taken: Record<string, number>;
  gaveUp: string[];
  switch: string;
}

export const title = "What hyprlayer holds for a Lead";

export const state = (v: Vars) => {
  const lead = `the ${v.cur} Lead${v.alive.includes(v.cur) ? " running" : " exited"}`;
  const switching = v.switch === "launching" ? ", its successor launching" : "";
  const read = Object.values(v.taken).reduce((a, b) => a + b, 0);
  const dropped = v.gaveUp.length ? `, ${v.gaveUp.length} given up` : "";
  return `${lead}${switching}, ${v.arrived.length} reports sent, ${read} read${dropped}`;
};

export const group = (v: Vars) => v.cur;

export const colors = { old: "blue", new: "green" };

const labels: Record<string, string> = {
  Keep: "a child's report is kept for the Lead",
  RecoverLate: "it is sent to a Lead that came back meanwhile",
  Relaunch: "the Lead is relaunched",
  Resend: "the relaunch sends what is held",
  Deliver: "a delivery try runs",
  TakeIn: "the Lead reads a report",
  Die: "the Lead's harness dies",
  Restart: "the server restarts",
  SwitchStart: "the Lead switches engines",
  SwitchUp: "the successor is up",
  SwitchFail: "the successor fails to launch",
};

export const step = (action: string) => labels[action] ?? action;
