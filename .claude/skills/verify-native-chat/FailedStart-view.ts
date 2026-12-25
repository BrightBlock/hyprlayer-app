interface Vars {
  server: string;
  pending: boolean;
  row: string;
  log: string[];
  harness: string;
  unprompted: boolean;
}

export const title = "A session start that never runs";

export const state = (v: Vars) => {
  const start = v.pending ? ", start waiting for its launch" : "";
  const harness = v.harness === "none" ? "" : `, harness ${v.harness}`;
  const empty = v.unprompted ? ", a retry ran without the prompt" : "";
  return `server ${v.server}, row ${v.row}, log [${v.log.join(", ")}]${start}${harness}${empty}`;
};

export const group = (v: Vars) => (v.server === "up" ? "up" : "restarting");

export const colors = { up: "blue", restarting: "orange" };

const labels: Record<string, string> = {
  FailStart: "the app leaves before the launch, or the launch fails",
  Launch: "the harness is started and given the prompt",
  HarnessUp: "the harness comes up",
  Store: "the server stores the next event",
  Stop: "the server stops",
  Recover: "the next server records the starts that never ran",
  Settle: "the next server settles the rows left live",
  Retry: "you press Retry",
};

export const step = (action: string) => labels[action] ?? action;
