interface Vars {
  running: boolean;
  prompt: string[];
  asking: boolean;
  stopped: boolean;
  stands: boolean;
  ended: number;
}

export const title = "A stop, and the background commands and notices that come after it";

const prompts: Record<string, string> = {
  person: "your message",
  agent: "another session's message",
  notice: "a notice from hyprlayer",
  wake: "the restart's wake",
  background: "a background command that ended",
};

export const state = (v: Vars) => {
  const asking = v.asking ? ", waiting for the hook" : "";
  const stopped = v.stopped ? ", your request is stopped" : "";
  const stands = v.stands ? ", the app remembers the stop" : "";
  const about = [...v.prompt].map((kind) => prompts[kind] ?? kind).join(" and ");
  const turn = v.running ? `claude working, last given ${about || "a command it answers itself"}` : "claude idle";
  return `${turn}${asking}${stopped}${stands}, ${v.ended} ended commands waiting`;
};

export const group = (v: Vars) => (v.stopped ? "stopped" : "open");

export const colors = { stopped: "orange", open: "blue" };

const labels: Record<string, string> = {
  Send: "a message is sent",
  Stop: "you press stop",
  DriverReads: "the app reads a line from claude",
  TakeIn: "claude gives the model the waiting messages",
  RunCommand: "claude answers a command itself",
  BackgroundEnds: "a background command ends",
  BeginBackground: "claude begins a turn for a command that ended",
  EndTurn: "the turn ends by itself",
  ClaudeReads: "claude reads a line from the app",
  Restart: "the server restarts and wakes the session",
};

export const step = (action: string) => labels[action] ?? action;
