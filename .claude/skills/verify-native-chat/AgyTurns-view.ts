interface Vars {
  alive: boolean;
  busy: boolean;
  cOpen: string[];
  streaming: boolean;
  vSeq: Record<string, string>;
  vLive: boolean;
}

export const title = "A composer session's turns, asks, steers and interrupts on antigravity (agy acp)";

const agy = (v: Vars) =>
  !v.alive ? "agy exited" : v.cOpen.length > 0 ? "agy asks" : v.busy ? "agy works" : "agy idle";

const app = (v: Vars) =>
  !v.vLive
    ? "the app shows it ended"
    : Object.keys(v.vSeq ?? {}).length > 0
      ? "the app asks you"
      : v.streaming
        ? "the app shows working"
        : "the app shows idle";

export const state = (v: Vars) => `${agy(v)}, ${app(v)}`;

export const group = (v: Vars) => (!v.alive ? "ended" : v.busy ? "turn" : "idle");

export const colors = { ended: "purple", turn: "blue", idle: "teal" };

const labels: Record<string, string> = {
  ClientSend: "you send a message",
  AgentCheck: "an agent's send finds the session live",
  AgentHold: "the send records the message and hands it to the driver",
  ClientAnswer: "you answer the ask",
  AgentAnswer: "the agent that spawned it answers the ask",
  Interrupt: "someone presses stop",
  AgyRead: "agy reads a JSON-RPC request",
  AgyRefuseAfterAnswer: "agy refuses a prompt written right after an ask answer as ask-open",
  AgyRefuseCancelling: "agy refuses a prompt ahead of session/cancel as cancelling",
  AgyAsk: "agy asks for approval",
  AgyOtherTool: "another tool call finishes",
  AgyFinish: "agy finishes the turn",
  AgyPromptErr: "agy fails the running prompt with an internal error",
  AgyExit: "agy exits",
  DriverRead: "the server reads agy's output",
  DriverStepEnds: "agy ends the reply it was writing",
  Relay: "the server stores the event",
  RelayResend: "the server sends a dropped message again",
  ClientReload: "the app reloads the transcript",
  ClientRestart: "you reload the app window",
  ClientResume: "you resume the session",
  Done: "everything settles",
};

export const step = (action: string) => labels[action] ?? action;
