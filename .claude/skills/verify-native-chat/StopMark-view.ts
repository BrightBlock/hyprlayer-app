interface Vars {
  turn: string;
  asking: boolean;
  stopped: boolean;
  stands: boolean;
  ended: number;
}

export const title = "A stop, and the background commands that end after it";

const turns: Record<string, string> = {
  none: "claude idle",
  msg: "claude answering you",
  notice: "claude reporting a background command",
};

export const state = (v: Vars) => {
  const asking = v.asking ? ", waiting for the hook" : "";
  const stopped = v.stopped ? ", your request is stopped" : "";
  const stands = v.stands ? ", the app remembers the stop" : "";
  return `${turns[v.turn] ?? v.turn}${asking}${stopped}${stands}, ${v.ended} ended commands waiting`;
};

export const group = (v: Vars) => (v.stopped ? "stopped" : "open");

export const colors = { stopped: "orange", open: "blue" };

const labels: Record<string, string> = {
  Send: "you send a message",
  Stop: "you press stop",
  DriverReads: "the app reads a line from claude",
  BeginMessage: "claude begins a message's turn",
  BackgroundEnds: "a background command ends",
  BeginNotice: "claude begins a turn for a command that ended",
  EndTurn: "the turn ends by itself",
  ClaudeReads: "claude reads a line from the app",
  Restart: "the server restarts and wakes the session",
};

export const step = (action: string) => labels[action] ?? action;
