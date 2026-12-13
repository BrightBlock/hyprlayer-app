// Raw RPC over the server's pipe or socket, or a JSON argv such as ["ssh", host, "<server> relay"]. argv: path cmd [args.json]. cmd 'start' starts a claude session (args: ws, input).
const fs = require("fs"), net = require("net"), cp = require("child_process");
const [path, cmd, raw] = process.argv.slice(2);
const args = raw ? JSON.parse(fs.readFileSync(raw, "utf8")) : {};
const sock = path.startsWith("[") ? relay(JSON.parse(path)) : net.connect(path);
function relay(argv) {
  const child = cp.spawn(argv[0], argv.slice(1), { stdio: ["pipe", "pipe", "inherit"] });
  return { on: (_, f) => child.stdout.on("data", f), write: (d) => child.stdin.write(d), end: () => child.stdin.end() };
}
let buf = Buffer.alloc(0), waiters = [], rid = 0;
sock.on("data", (d) => { buf = Buffer.concat([buf, d]); pump(); });
function pump() {
  for (;;) {
    if (!buf.length) return;
    const tag = String.fromCharCode(buf[0]);
    if (tag === "C") { const nl = buf.indexOf(10); if (nl < 0) return; const f = JSON.parse(buf.slice(1, nl).toString()); buf = buf.slice(nl + 1); waiters.forEach((w) => w(f)); }
    else if (tag === "D" || tag === "P") { if (buf.length < 5) return; const n = buf.readUInt32LE(1); if (buf.length < 5 + n) return; buf = buf.slice(5 + n); }
    else { console.error("unexpected tag", tag); process.exit(2); }
  }
}
const send = (o) => sock.write("C" + JSON.stringify(o) + "\n");
const next = (pred) => new Promise((res) => { const w = (f) => { if (pred(f)) { waiters = waiters.filter((x) => x !== w); res(f); } }; waiters.push(w); });
async function call(name, body, kind = "request") {
  const id = ++rid; send({ [kind]: { id, body: { [name]: body } } });
  const key = kind === "request" ? "response" : "stream_response";
  const f = await next((f) => f[key] && f[key].id === id);
  const out = JSON.stringify(f[key].outcome); console.log(name, "->", process.env.RPC_FULL ? out : out.slice(0, 3000)); return f[key].outcome;
}
(async () => {
  send({ hello: { protocol_version: 1 } });
  console.log("hello:", JSON.stringify(await next((f) => f.hello || f.hello_ack || true)).slice(0, 300));
  if (cmd === "start") {
    const out = await call("start_stage_session", { workstream_id: args.ws, stage: "general", input: args.input, attached_docs: [],
      opts: { harness: "claude", model: null, effort: null, permission_mode: null, prompt_name: null, client_message_id: null } }, "stream_request");
    const sid = JSON.stringify(out).match(/"session":\{"id":"([^"]+)"/)[1]; console.log("session:", sid);
    await call("launch_and_converse", { session_id: sid });
  } else await call(cmd, args);
  sock.end(); setTimeout(() => process.exit(0), 200);
})().catch((e) => { console.error(e); process.exit(1); });
