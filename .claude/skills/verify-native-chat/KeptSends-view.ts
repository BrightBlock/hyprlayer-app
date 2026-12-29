interface Vars {
  desk: string;
  chip: string[];
  up: boolean;
  harness: string;
  leftover: number[];
  inbox: number[];
  log: number[];
  rows: number[];
  unstored: number[];
  releasing: number[];
  takenBack: [number, number][];
  remembers: boolean;
  given: number[];
}

export const title = "Two messages you type, across a crash, a dropped link, a rewind and a Stop";

const chips: Record<string, string> = {
  new: "not typed",
  queued: "waiting here",
  sent: "sent, unanswered",
  gone: "handled",
  back: "back in the composer",
};

const list = (about: string, messages: number[]) =>
  messages.length ? `, ${about} ${messages.join(", ")}` : "";

export const state = (v: Vars) => {
  const mine = v.chip.map((chip, at) => `${at + 1} ${chips[chip] ?? chip}`).join(", ");
  const server = v.up ? `server up, claude ${v.harness === "up" ? "runs" : "is not running"}` : "server down";
  return `app ${v.desk === "on" ? "connected" : "away"}: ${mine}; ${server}${list("kept", [...v.rows])}${list("claude has yet to read", v.inbox)}${list("a leftover has yet to read", v.leftover)}${list("shown", v.log)}${list("read", v.given)}${list("read, and not yet in the chat", v.unstored)}${list("stopped, and still kept", [...v.releasing])}${list("taken back", [...v.takenBack].map(([message]) => message))}${v.remembers ? ", claude still knows what a rewind cut" : ""}`;
};

export const group = (v: Vars) => (!v.up ? "down" : v.desk === "on" ? "connected" : "away");

export const colors = { connected: "blue", away: "orange", down: "red" };

const labels: Record<string, string> = {
  Type: "you type a message",
  Send: "the app sends the next one",
  Wake: "the server starts claude again",
  Serve: "the server takes a send",
  ClaudeReads: "claude reads a message",
  LosesTrack: "the server forgets that it sent a message on",
  Stores: "the chat shows what claude read",
  Releases: "the server forgets a stopped message",
  TurnEnds: "the turn ends",
  DeskReads: "the app reads what the server said",
  LinkDrops: "the link drops, or you close the app",
  Reconnects: "the app comes back and reads the chat",
  ServerStops: "the server stops or crashes",
  LeftoverReads: "the claude that outlived the server reads a message",
  ServerStarts: "the next server starts",
  Rewind: "another device rewinds",
  RewindTorn: "another device rewinds, and the server crashes halfway",
  Stop: "you press stop or force stop",
};

export const step = (action: string) => labels[action] ?? action;
