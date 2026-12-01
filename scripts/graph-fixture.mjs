#!/usr/bin/env node
// Runs Tauri's own graph.ts and KnowledgeGraph.tsx layout code under JavaScriptCore (macOS, Linux)
// and V8 (Windows' WebView2), and writes the reference the GPUI port's tests compare against.
//
//   node scripts/graph-fixture.mjs           # rewrite the fixture from JSC's run
//   node scripts/graph-fixture.mjs --check   # exit 1 when the fixture is stale
//   node scripts/graph-fixture.mjs --seed <dir>   # write the "thirty" docs under <dir>, oldest first,
//                                                 # so every server lists them in one mtime order
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, utimesSync, writeFileSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

const root = new URL("..", import.meta.url).pathname;
const out = join(root, "crates/hyprlayer-desktop/src/features/dashboard/graph.fixture.json");
const JSC = "/System/Library/Frameworks/JavaScriptCore.framework/Versions/Current/Helpers/jsc";

const read = (rel) => readFileSync(join(root, rel), "utf8");
const fn = (src, name) => {
  const m = src.match(new RegExp(`^(export )?function ${name}\\b[\\s\\S]*?^}`, "m"));
  if (!m) throw new Error(`no function ${name}`);
  return m[0].replace(/^export /, "");
};

function engineSource() {
  const graph = read("src/features/dashboard/graph.ts")
    .replace(/^import .*$/gm, "")
    .replace(/^export /gm, "");
  const kg = read("src/features/dashboard/KnowledgeGraph.tsx");
  const consts = kg.match(/^const [A-Z_]+ = [^;]+;$/gm).join("\n");
  const pieces = [
    fn(read("src/features/library/text.ts"), "docTitle"),
    graph,
    consts,
    ...["spread", "curvedPath", "truncate", "clamp"].map((n) => fn(kg, n)),
  ];
  return stripTypeScriptTypes(pieces.join("\n\n"));
}

// KnowledgeGraph's memos and effect, as the component runs them.
const HARNESS = `
const f64 = new Float64Array(1);
const u32 = new Uint32Array(f64.buffer);
const bits = (x) => {
  f64[0] = x;
  return u32[1].toString(16).padStart(8, "0") + u32[0].toString(16).padStart(8, "0");
};
function run({ cases, types, titles }) {
  return {
    cases: cases.map(({ name, docs }) => {
      const full = buildGraph(docs);
      const connected = full.nodes.filter((n) => n.degree > 0);
      const graph = connected.length > 0 ? { nodes: connected, edges: full.edges } : full;
      const iterations = graph.nodes.length > 140 ? 220 : 300;
      const layout = spread(simulate(graph, { width: WIDTH, height: HEIGHT, iterations }));
      const ranked = [...graph.nodes].sort((a, b) => b.degree - a.degree);
      const glow = ranked.slice(0, GLOW_NODES).filter((n) => n.degree >= 3).map((n) => n.id);
      const hub = ranked[0] && ranked[0].degree > 0 ? ranked[0].id : null;
      const at = new Map(graph.nodes.map((n, i) => [n.id, i]));
      return {
        name,
        iterations,
        nodes: graph.nodes.map((n) => ({ id: n.id, type: n.type, degree: n.degree })),
        edges: graph.edges.map((e) => [e.source, e.target, e.kind]),
        layout: layout.map((p) => [bits(p.x), bits(p.y)]),
        glow,
        hub,
        paths: graph.edges.map((e, i) => curvedPath(layout[at.get(e.source)], layout[at.get(e.target)], i)),
      };
    }),
    types: types.map((t) => [t, typeColor(t)]),
    titles: titles.map((t) => {
      const cut = truncate(t, 36);
      return [t, Array.from({ length: cut.length }, (_, i) => cut.charCodeAt(i))];
    }),
  };
}
(globalThis.print ?? console.log)(JSON.stringify(run(INPUT)));
`;

function doc(id, fm, relPath) {
  return {
    id,
    relPath: relPath ?? id.replace(/^\//, ""),
    project: null,
    area: { kind: "shared" },
    scope: "shared",
    profile: null,
    backend: "git",
    fm: { title: null, type: null, related: [], tags: [], ticket: null, ...fm },
    fmWarnings: [],
    mtimeMs: 0,
    sizeBytes: 0,
  };
}

// About thirty docs as an agent fleet files them: five topics, cross links, stray docs.
function thirty() {
  const topics = ["auth", "billing", "search", "dashboard", "sync"];
  const docs = [];
  topics.forEach((topic, t) => {
    const T = topic[0].toUpperCase() + topic.slice(1);
    const ticket = `ENG-${101 + t}`;
    docs.push(
      doc(`/shared/research/${topic}-research.md`, {
        title: `${T} research`, type: "research", tags: [topic], ticket,
      }),
      doc(`/shared/plans/${topic}-plan.md`, {
        title: `${T} plan`, type: "plan", related: [`${T} research`], tags: [topic],
      }),
      doc(`/shared/handoffs/${topic}-handoff.md`, {
        title: `${T} handoff`, type: "handoff", related: [`[[${topic}-plan]]`], ticket,
      }),
      doc(`/shared/prs/${topic}-pr.md`, {
        title: `${T} PR`, type: "pr", related: [`${topic}-plan.md`, `${T} handoff`], tags: [topic],
      }),
      doc(`/shared/notes/${topic}-note.md`, {
        title: `${T} notes`, type: "note", related: [`${T} research`], tags: [topic, "notes"],
      }),
    );
  });
  docs.push(
    doc("/shared/adr/0001-storage.md", {
      title: "ADR 1: storage", type: "adr", related: ["Sync plan", "Auth research", "Billing plan"],
    }),
    doc("/shared/specs/api.md", {
      title: "API spec", type: "spec", related: ["Search plan", "Dashboard plan", "ADR 1: storage"],
      tags: ["notes"],
    }),
    doc("/shared/notes/scratch.md", { title: "Scratch", type: "note" }),
    doc("/shared/notes/ideas.md", { title: "Ideas", type: "other" }),
    doc("/shared/misc/untyped.md", { title: "Untyped" }),
  );
  return docs;
}

// Deterministic links over many docs, past the 140-node iteration cut.
function big() {
  let seed = 7;
  const next = () => (seed = (seed * 1103515245 + 12345) % 2147483648);
  const types = ["research", "plan", "handoff", "pr", "note", "spec", "other"];
  return Array.from({ length: 160 }, (_, i) =>
    doc(`/big/d${i}.md`, {
      title: `Doc ${i}`,
      type: types[i % types.length],
      related: i === 0 ? [] : [`Doc ${Math.floor(i / 2)}`, ...(i % 5 === 0 ? [`d${next() % i}.md`] : [])],
      tags: i % 9 === 0 ? [`t${i % 4}`] : [],
    }),
  );
}

function chain() {
  return Array.from({ length: 12 }, (_, i) =>
    doc(`/n${i}.md`, { title: `N${i}`, related: i > 0 ? [`N${i - 1}`] : [] }),
  );
}

// Sixteen nodes of degree 4, so the glow's top 12 cut falls inside a tie.
function ring() {
  return Array.from({ length: 16 }, (_, i) =>
    doc(`/r${i}.md`, { title: `R${i}`, type: "plan", related: [`R${(i + 1) % 16}`, `R${(i + 2) % 16}`] }),
  );
}

const INPUT = {
  cases: [
    { name: "empty", docs: [] },
    { name: "single", docs: [doc("/a.md", { title: "A" })] },
    { name: "isolated", docs: ["a", "b", "c"].map((n) => doc(`/${n}.md`, { title: n.toUpperCase() })) },
    { name: "pair", docs: [doc("/a.md", { title: "A", related: ["B"] }), doc("/b.md", { title: "B", type: "plan" })] },
    { name: "chain", docs: chain() },
    { name: "ring", docs: ring() },
    { name: "thirty", docs: thirty() },
    { name: "big", docs: big() },
  ],
  types: [
    "research", "plan", "handoff", "pr", "note", "other", "", "spec", "adr", "decision", "RFC",
    "\u{1F4C4}draft", "décision", "a-very-long-type-name-that-wraps-the-thirty-two-bit-hash-again",
  ],
  titles: [
    "Short", "x".repeat(36), "y".repeat(37), "A title that runs well past the label's limit",
    "\u{1F600}".repeat(20), "été ".repeat(12),
  ],
};

function runIn(engine, source) {
  const dir = mkdtempSync(join(tmpdir(), "graph-fixture-"));
  const file = join(dir, "run.js");
  writeFileSync(file, `const INPUT = ${JSON.stringify(INPUT)};\n${source}\n${HARNESS}`);
  return JSON.parse(execFileSync(engine === "jsc" ? JSC : process.execPath, [file], { maxBuffer: 1 << 26 }).toString());
}

function hex(b) {
  const v = new DataView(new ArrayBuffer(8));
  v.setUint32(0, parseInt(b.slice(0, 8), 16));
  v.setUint32(4, parseInt(b.slice(8), 16));
  return v.getFloat64(0);
}

// The largest coordinate difference between two runs, in stage units.
function drift(a, b) {
  let max = 0;
  a.cases.forEach((c, i) =>
    c.layout.forEach((p, j) => {
      const q = b.cases[i].layout[j];
      max = Math.max(max, Math.abs(hex(p[0]) - hex(q[0])), Math.abs(hex(p[1]) - hex(q[1])));
    }),
  );
  return max;
}

const args = process.argv.slice(2);
if (args[0] === "--seed") {
  const dir = args[1];
  for (const [i, d] of thirty().entries()) {
    const path = join(dir, d.relPath.replace(/^shared\//, ""));
    mkdirSync(dirname(path), { recursive: true });
    const fm = d.fm;
    const list = (k, v) => (v.length ? `${k}:\n${v.map((x) => `  - "${x}"`).join("\n")}\n` : "");
    writeFileSync(
      path,
      `---\ntitle: "${fm.title}"\n${fm.type ? `type: ${fm.type}\n` : ""}${fm.ticket ? `ticket: ${fm.ticket}\n` : ""}` +
        `${list("related", fm.related)}${list("tags", fm.tags)}---\n\n# ${fm.title}\n`,
    );
    const at = 1_700_000_000 + i * 60;
    utimesSync(path, at, at);
  }
  process.exit(0);
}

const source = engineSource();
const jsc = runIn("jsc", source);
const v8 = runIn("node", source);
const fixture = JSON.stringify({ input: INPUT, jsc, v8Drift: drift(jsc, v8) }, null, 1) + "\n";
if (args[0] === "--check") {
  const same = readFileSync(out, "utf8") === fixture;
  console.log(same ? "graph fixture is current" : "graph fixture is stale: run node scripts/graph-fixture.mjs");
  process.exit(same ? 0 : 1);
}
writeFileSync(out, fixture);
console.log(`wrote ${out}; V8 drifts from JSC by at most ${drift(jsc, v8)} stage units`);
