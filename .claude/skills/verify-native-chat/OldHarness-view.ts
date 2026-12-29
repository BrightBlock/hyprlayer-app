interface Vars {
  alive: number[];
  leaving: number[];
  live: number;
  restarts: string[];
  reused: number[];
  struck: boolean;
}

export const title = "A Restart while the old agent process is still ending";

export const state = (v: Vars) => {
  const leaving = new Set(v.leaving);
  const alive = [...v.alive].map((h) => `${h}${leaving.has(h) ? " (told to end)" : ""}`).join(", ");
  const restarts = v.restarts.filter((r) => r !== "idle").map((r) => `, a Restart ${r}`).join("");
  const reused = [...v.reused].length ? `; other programs now have the pids of ${[...v.reused].join(", ")}` : "";
  return `running: ${alive || "none"}; messages go to ${v.live || "nobody"}${restarts}${reused}${v.struck ? "; one of them was killed" : ""}`;
};

export const group = (v: Vars) => (v.live ? "live" : "none");

export const colors = { live: "blue", none: "orange" };

const labels: Record<string, string> = {
  Restart: "someone presses Restart",
  Dies: "the old process ends",
  PidReused: "another program gets a dead process's pid",
  Force: "hyprlayer force-kills the old process",
  RelayEnds: "the server hears that it ended",
  Gone: "the Restart sees it gone",
  GivesUp: "the Restart stops waiting",
  Launch: "the new process starts",
};

export const step = (action: string) => labels[action] ?? action;
