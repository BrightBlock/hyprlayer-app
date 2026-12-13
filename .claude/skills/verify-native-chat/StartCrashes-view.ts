interface Vars {
  binaryOk: boolean;
  alive: boolean;
  crashes: number;
  card: boolean;
  msg: string;
  autoLaunches: number;
}

export const title = "Relaunching a harness that exits at start";

export const state = (v: Vars) => {
  const binary = v.binaryOk ? "binary works" : "binary exits at start";
  const harness = v.alive ? ", harness up" : "";
  const card = v.card ? ", failed-start card shown" : "";
  return `${binary}${harness}, ${v.crashes} crashes in a row, ${v.autoLaunches} resend launches${card}, message ${v.msg}`;
};

export const group = (v: Vars) => (v.binaryOk ? "fixed" : "broken");

export const colors = { fixed: "blue", broken: "orange" };

const labels: Record<string, string> = {
  ClientResume: "the queue resends, resuming the session",
  ClientSend: "the queue sends the message",
  HarnessCrash: "the harness exits before it comes up",
  HarnessUp: "the harness comes up",
  HarnessTakes: "the harness takes the message",
  FixBinary: "you fix the binary",
  PersonRetry: "you press Retry or send",
};

export const step = (action: string) => labels[action] ?? action;
