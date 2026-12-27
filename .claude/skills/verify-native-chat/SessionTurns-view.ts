interface Vars {
  alive: boolean;
  busy: boolean;
  cOpen: string[];
  streaming: boolean;
  vOpen: string[];
  vLive: boolean;
}

export const title = "A composer session's turns, asks and interrupts";

const claude = (v: Vars) =>
  !v.alive ? "claude exited" : v.cOpen.length > 0 ? "claude asks" : v.busy ? "claude works" : "claude idle";

const app = (v: Vars) =>
  !v.vLive ? "the app shows it ended" : v.vOpen.length > 0 ? "the app asks you" : v.streaming ? "the app shows working" : "the app shows idle";

export const state = (v: Vars) => `${claude(v)}, ${app(v)}`;

export const group = (v: Vars) => (!v.alive ? "ended" : v.busy ? "turn" : "idle");

export const colors = { ended: "purple", turn: "blue", idle: "teal" };

const labels: Record<string, string> = {
  ClientSend: "you send a message",
  ClientNow: "you send a message now",
  ClientNowWaiting: "you ask for a waiting message now",
  ClientWithdraw: "you take a waiting message back",
  DriverNow: "the server tells claude to stop for the message sent now",
  AgentCheck: "an agent's send finds the session live",
  AgentHold: "the send records the message and hands it to the driver",
  ClientAnswer: "you answer the ask",
  AgentAnswer: "the agent that spawned it answers the ask",
  Interrupt: "someone presses stop",
  ClaudeRead: "claude reads its input",
  ClaudeAsk: "claude asks for permission",
  ClaudeTakeQueued: "claude takes in a queued message",
  ClaudeRemoteAnswer: "the ask is answered on claude.ai or by a hook",
  ClaudeToolDone: "the tool allowed elsewhere finishes",
  ClaudeFinish: "claude finishes the turn",
  ClaudeStartQueued: "claude starts the queued message",
  ClaudeOpensOwn: "claude opens a turn itself",
  ClaudeExit: "claude exits",
  DriverRead: "the server reads claude's output",
  ClaudeReadContext: "claude answers what its context holds",
  ClaudeContext: "claude's context changes",
  DriverReadContext: "the server reads claude's context answer",
  ContextAnswered: "the meter takes the answer",
  ContextTimesOut: "the meter gives up on an answer",
  Relay: "the server stores the event",
  RelayResend: "the server sends a dropped message again",
  ClientRecv: "the app receives the event",
  ClientReload: "the app reloads the transcript",
  ClientRestart: "you reload the app window",
  ClientResume: "you resume the session",
  Done: "everything settles",
};

export const step = (action: string) => labels[action] ?? action;
