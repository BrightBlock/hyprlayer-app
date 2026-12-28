interface Vars {
  alive: boolean;
  running: boolean;
  cOpen: string[];
  streaming: boolean;
  vOpen: string[];
}

export const title = "A composer session's turns, steers, asks and stops on OpenCode 2";

const server = (v: Vars) =>
  !v.alive ? "OpenCode is down" : v.cOpen.length > 0 ? "OpenCode asks" : v.running ? "OpenCode runs" : "OpenCode idle";

const app = (v: Vars) =>
  v.vOpen.length > 0 ? "the app asks you" : v.streaming ? "the app shows working" : "the app shows idle";

export const state = (v: Vars) => `${server(v)}, ${app(v)}`;

export const group = (v: Vars) => (!v.alive ? "down" : v.running ? "turn" : "idle");

export const colors = { down: "purple", turn: "blue", idle: "teal" };

const labels: Record<string, string> = {
  ClientSend: "you send a message, or steer one into the running turn",
  AgentSend: "an agent sends a message",
  ClientTakeBack: "you take back a waiting message",
  OcTake: "OpenCode withdraws it, or the request fails",
  TakeEnds: "the server answers whether it was taken back",
  ClientAnswer: "you answer the ask",
  AgentAnswer: "the agent that spawned it answers the ask",
  Interrupt: "someone presses stop",
  OcPost: "OpenCode handles the server's next request",
  Answered: "the server reads OpenCode's answer to a prompt",
  OcWake: "a subagent's result wakes the OpenCode session",
  OcDeliver: "OpenCode's run reads the next inbox message",
  OcReply: "OpenCode answers it",
  OcAsk: "OpenCode asks for permission",
  OcElsewhereReply: "the ask is answered in another OpenCode client",
  OcFinish: "OpenCode's run ends",
  OcDown: "the OpenCode server dies",
  ServerExited: "the server reports the OpenCode server's death",
  SseDrop: "an event never reaches the server",
  DriverRead: "the server reads OpenCode's event",
  RbStart: "the server starts to read back what OpenCode holds",
  RbRead: "OpenCode answers one of the read-back's requests",
  Resync: "the server takes in what OpenCode holds, after a gap or a stop that found no run",
  Relay: "the server stores the event",
  RelayExited: "the server drops the session's driver",
  RelayResend: "the server sends a handed-back message again",
  ClientReload: "the app reloads the transcript",
  Done: "everything settles",
};

export const step = (action: string) => labels[action] ?? action;
