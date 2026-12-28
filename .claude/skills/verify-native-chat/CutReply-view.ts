interface Vars {
  server: string;
  harness: boolean;
  got: number;
  pieces: unknown[];
}

export const title = "A reply's text, from the harness to the chat's log";

const server = (v: Vars) =>
  ({ up: "the server runs", stopping: "the server is stopping", down: "the server is down" })[v.server] ??
  "the server is starting";

const text = (v: Vars) =>
  v.got > 0 ? "a reply is being written" : v.pieces.length > 0 ? "part of a reply is saved" : "no reply is unfinished";

export const state = (v: Vars) => `${server(v)}, ${text(v)}`;

export const group = (v: Vars) => (v.server === "up" ? (v.harness ? "running" : "idle") : "down");

export const colors = { down: "purple", running: "blue", idle: "teal" };

const labels: Record<string, string> = {
  Begins: "a turn begins, by a message or by itself",
  Delta: "the agent writes more of its reply",
  ActorReads: "the server takes it in",
  SaveDue: "the server saves what is new of the reply",
  Ends: "the reply ends and is stored",
  TurnEnds: "the turn ends",
  HarnessExits: "the agent's process exits, and what it wrote is stored",
  Resumes: "the session is resumed",
  Rewinds: "you rewind the chat",
  RewindsLive: "you rewind the chat while the agent's process runs",
  Killed: "the server is killed",
  Stops: "the server is asked to stop",
  StoppedExit: "the server hears the agent's exit and saves",
  StopSaves: "the server saves every unfinished reply and stops",
  Starts: "the server starts",
  Settles: "the server stores what was saved as the reply",
  Done: "everything settles",
};

export const step = (action: string) => labels[action] ?? action;
