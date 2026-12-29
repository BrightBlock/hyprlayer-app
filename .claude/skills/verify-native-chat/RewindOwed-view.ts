interface Vars {
  kind: string;
  up: boolean;
  runs: boolean;
  chat: number[];
  file: number[];
  mem: number[];
  owed: number[];
  asked: number[];
}

export const title = "What a rewind leaves the chat and the agent holding";

const turns = (list: number[]) => (list.length ? list.join(", ") : "none");

export const state = (v: Vars) => {
  const agent = v.runs ? `running, with turns ${turns(v.mem)} in mind` : `not running; a launch brings back ${turns(v.file)}`;
  const owed = v.owed.length ? `; it still has to drop turns (it held ${v.owed.join(" or ")})` : "";
  const asked = v.asked.length ? `; a rewind to ${v.asked[0]} turns is stored` : "";
  return `the chat shows turns ${turns(v.chat)}; ${v.kind} is ${agent}${owed}${asked}${v.up ? "" : "; the server is down"}`;
};

export const group = (v: Vars) => (!v.up ? "down" : v.runs ? "running" : "stopped");

export const colors = { down: "red", running: "blue", stopped: "orange" };

const labels: Record<string, string> = {
  Say: "someone sends a message and it is answered",
  Rewind: "someone rewinds the chat",
  Peel: "claude drops its newest turn",
  Reverts: "codex cuts its thread",
  Refuses: "the agent refuses",
  CutLog: "the chat is cut",
  CutFails: "the chat cannot be cut, and the rewind is refused",
  FinishesCut: "the stored rewind cuts the chat",
  RevertsAtRest: "OpenCode reverts its session",
  Echoes: "a message the agent had read reaches the chat",
  Launches: "the agent starts",
  Inits: "the chat learns which conversation the agent opened",
  Reads: "someone restarts the agent, and waits for their turn",
  Restarts: "the restart stops the agent",
  LaunchFails: "the agent does not start",
  Dies: "the server dies",
  Starts: "the server starts again",
};

export const step = (action: string) => labels[action] ?? action;
