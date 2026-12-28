interface Vars {
  server: string;
  proc: string;
  personStopped: boolean;
  held: string[];
}

export const title = "An agent's message and a child's report, until claude has read them";

const names: Record<string, string> = { msg: "the agent's message", note: "the child's report" };

const claude = (v: Vars) =>
  v.proc === "up"
    ? "claude is up"
    : v.proc === "leaving"
      ? "claude is on its way out"
      : v.personStopped
        ? "you stopped the session"
        : "no claude runs";

export const state = (v: Vars) => {
  const held = [...v.held].map((item) => names[item] ?? item).join(" and ");
  const server = v.server === "stopping" ? "the server is stopping, " : "";
  return `${server}${claude(v)}, the server keeps ${held || "nothing"}`;
};

export const group = (v: Vars) => (v.server === "stopping" ? "stopping" : v.proc === "up" ? "up" : "down");

export const colors = { stopping: "orange", up: "blue", down: "purple" };

const labels: Record<string, string> = {
  Send: "it is sent to the session",
  Revive: "the send resumes the session",
  LastTry: "the child's report is raised as the server stops",
  RefusedAsItStops: "the agent hears that the server is stopping",
  ClaudeReads: "claude reads what it was given",
  Relay: "the server stores the event",
  Exit: "claude exits",
  Stop: "someone presses stop",
  PersonKills: "you end the session",
  PersonResumes: "you resume the session",
  Relaunch: "the session is restarted",
  Relaunched: "the new claude starts",
  ServerStops: "the server begins to stop",
  ServerRestarts: "the server is gone, and a new one starts",
  Sweep: "the new server resumes a session it still keeps something for",
  Done: "everything settles",
};

export const step = (action: string) => labels[action] ?? action;
