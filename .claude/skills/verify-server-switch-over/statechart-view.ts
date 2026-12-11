interface Vars {
  srv: string;
  srvVer: number;
  stopping: number;
  work: boolean;
  shell: boolean;
  conn: Record<string, string>;
  ver: Record<string, number>;
  updates: number;
}

export const title = "Updating and swapping a hyprlayer server under its desktops";

export const state = (v: Vars) => {
  const server =
    v.srv === "up" ? `Server ${v.srvVer} up` : v.stopping ? "Server stopping" : "No server";
  const busy = [v.work && "an agent at work", v.shell && "a shell"].filter(Boolean);
  const desktops = Object.entries(v.conn)
    .map(([c, s]) => (s === "attached" ? `${c} on ${v.ver[c]}` : `${c} ${s}`))
    .join(", ");
  return `${server}${busy.length ? ` (${busy.join(", ")})` : ""}; ${desktops}`;
};

export const group = (v: Vars) =>
  v.srv === "down" ? "down" : v.updates > 0 ? "updated" : "running";

export const colors = { running: "green", updated: "blue", down: "red" };
