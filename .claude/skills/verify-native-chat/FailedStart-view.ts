interface Vars {
  server: string;
  pending: boolean;
  row: string;
  log: string[];
  harness: string;
  orphan: boolean;
  left: string;
  transcript: string;
  taken: number;
  unprompted: boolean;
  alone: boolean;
}

export const title = "A session start that never runs";

export const state = (v: Vars) => {
  const start = v.pending ? ", start waiting for its launch" : "";
  const harness = v.harness === "none" ? "" : `, ${v.orphan ? "leftover " : ""}harness ${v.harness}`;
  const left = v.left === "none" ? "" : ", a leftover startup could not end";
  const file = v.transcript === "bare" ? ", claude's conversation has no message in it" : "";
  const taken = v.taken ? `, prompt read ${v.taken}x` : "";
  const empty = v.unprompted ? ", a retry ran without the prompt" : "";
  const alone = v.alone ? ", the server relaunched it by itself" : "";
  return `server ${v.server}, row ${v.row}, log [${v.log.join(", ")}]${start}${harness}${left}${file}${taken}${empty}${alone}`;
};

export const group = (v: Vars) => (v.server === "up" ? "up" : "restarting");

export const colors = { up: "blue", restarting: "orange" };

const labels: Record<string, string> = {
  FailStart: "the app leaves before the launch, or the launch fails",
  Launch: "the harness is started and given the prompt",
  Boots: "claude makes its conversation file",
  LeftoverGoesOn: "the leftover goes on",
  HarnessUp: "the harness comes up",
  Store: "the server stores the next event",
  Stop: "the server stops or crashes",
  Recover: "the next server records the starts that never ran",
  Settle: "the next server settles the rows left live",
  Wake: "the next server wakes the sessions it cut off",
  Retry: "you press Retry",
  RetryRefused: "you press Retry and claude refuses it",
};

export const step = (action: string) => labels[action] ?? action;
