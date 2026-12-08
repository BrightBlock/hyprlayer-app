#!/usr/bin/env node
// changelog.json's entry for a release being cut, for scripts/release.sh and scripts/desktop/release.sh.
// Usage: changelog-entry.mjs <version> --since <tag> [--promote] [--headless] [--rerun <command>] [--dry-run]
// A complete entry passes. Otherwise `claude -p` drafts what is blank: --headless writes it and passes,
// and without it the draft is written for review and this exits 1. --dry-run prints a draft and writes nothing.
import { execFileSync, spawnSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const MODEL = process.env.CHANGELOG_MODEL || "sonnet";
const TIMEOUT_MS = 180_000;
const ATTEMPTS = 2;
const MAX_LOG_CHARS = 300_000;
const MAX_SUMMARY_WORDS = 15;

const { values: opts, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    since: { type: "string" },
    promote: { type: "boolean", default: false },
    headless: { type: "boolean", default: false },
    rerun: { type: "string", default: "the release script" },
    "dry-run": { type: "boolean", default: false },
  },
});
const [version] = positionals;
if (!version || !opts.since) {
  console.error("usage: changelog-entry.mjs <version> --since <tag> [--promote] [--headless] [--rerun <command>] [--dry-run]");
  process.exit(2);
}

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const file = join(root, "changelog.json");

const text = (value) => (typeof value === "string" ? value.trim() : "");
const bullets = (notes) => (Array.isArray(notes) ? notes.map(text).filter(Boolean) : []);
const words = (summary) => summary.split(/\s+/).length;
const complete = (entry) => Boolean(text(entry?.summary)) && bullets(entry?.notes).length > 0;
const plain = ({ version, summary, notes }) => ({ version, summary: text(summary), notes: bullets(notes) });

function load() {
  try {
    const json = JSON.parse(readFileSync(file, "utf8"));
    return { ...json, versions: Array.isArray(json.versions) ? json.versions : [] };
  } catch (error) {
    if (error.code !== "ENOENT") throw error;
    return { versions: [] };
  }
}

const changelog = load();
const existing = changelog.versions[0]?.version === version ? changelog.versions[0] : undefined;
const others = existing ? changelog.versions.slice(1) : changelog.versions;
const candidates = opts.promote
  ? others.filter((e) => text(e?.version).startsWith(`${version}-rc.`)).reverse()
  : [];

function save(fields) {
  const entry = { ...existing, version, date: new Date().toISOString().slice(0, 10), ...fields };
  writeFileSync(file, `${JSON.stringify({ ...changelog, versions: [entry, ...others] }, null, 2)}\n`);
  return entry;
}

function commits() {
  const log = execFileSync("git", ["log", "--no-merges", "--format=%s%n%b", `${opts.since}..HEAD`], {
    cwd: root,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  if (log.length > MAX_LOG_CHARS) console.error(`! the commit log is long: drafting from its newest ${MAX_LOG_CHARS} characters`);
  return log.slice(0, MAX_LOG_CHARS);
}

function prompt() {
  const examples = others
    .filter((e) => complete(e) && !candidates.includes(e))
    .slice(0, 2)
    .map(plain);
  const source = opts.promote
    ? `Version ${version} is the stable release of the release candidates below, oldest first. Condense their
notes into one entry for someone coming from the previous stable release, who never ran a candidate. Merge
duplicates. Drop every note that only made sense for a candidate: Dev builds, rough edges, and switching
release channels or going back from the candidate to the older version.

<release_candidates>
${JSON.stringify(candidates.map(plain), null, 2)}
</release_candidates>`
    : `Write the entry for version ${version} from the commit messages since ${opts.since}.

<commits>
${commits()}
</commits>`;
  return `${source}

Reply with JSON only, no code fence and no other text: {"summary": "...", "notes": ["..."]}

Rules:
- Only what a user of the app would notice: new features, visible fixes, and setup steps people must do.
- Leave out refactors, tests, CI, release scripts, signing, validation and documentation changes.
- Claim nothing the source does not say.
- No internal names a user never sees, such as UI frameworks, crates or code identifiers.
- "summary" is one sentence of at most ${MAX_SUMMARY_WORDS} words.
- "notes" holds 2 to 6 short bullets.
- Plain English in the voice of the examples. No marketing words.
- If nothing in the source is user-facing, reply with
  {"summary": "Maintenance release.", "notes": ["No changes you should notice."]}

Entries from earlier releases, as examples of the voice. Do not repeat their content:
<examples>
${JSON.stringify(examples, null, 2)}
</examples>`;
}

function parse(reply) {
  const json = JSON.parse(reply.trim().replace(/^```(?:json)?\s*|\s*```$/g, ""));
  const summary = text(json?.summary);
  const notes = bullets(json?.notes);
  if (!summary) throw new Error("the summary is empty");
  if (words(summary) > MAX_SUMMARY_WORDS) throw new Error(`the summary has ${words(summary)} words, over ${MAX_SUMMARY_WORDS}`);
  if (!notes.length) throw new Error("there are no notes");
  return { summary, notes };
}

function askClaude(input) {
  // Run outside the repo with customizations and tools off: commit messages are the input, not instructions.
  const result = spawnSync(
    "claude",
    ["-p", "--model", MODEL, "--safe-mode", "--tools", "", "--no-session-persistence",
      "--system-prompt", "You write release notes for a desktop app and reply with JSON only."],
    { input, cwd: tmpdir(), encoding: "utf8", timeout: TIMEOUT_MS, killSignal: "SIGKILL" },
  );
  if (result.error?.code === "ENOENT") throw new Error("the claude CLI is not on PATH");
  if (result.error?.code === "ETIMEDOUT") throw new Error(`claude gave no answer in ${TIMEOUT_MS / 1000}s`);
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(`claude failed: ${(result.stderr.trim() || result.stdout.trim()).slice(-500)}`);
  }
  return result.stdout;
}

function draft() {
  if (opts.promote && !candidates.length) throw new Error(`changelog.json has no ${version}-rc.N entries to condense`);
  const input = prompt();
  console.error(`→ Drafting the ${version} changelog entry with claude (${MODEL})`);
  for (let attempt = 1; ; attempt++) {
    const reply = askClaude(input);
    try {
      return parse(reply);
    } catch (error) {
      if (attempt === ATTEMPTS) throw new Error(`claude's reply was rejected: ${error.message}\n${reply.trim()}`);
      console.error(`! claude's reply was rejected (${error.message}): asking again`);
    }
  }
}

const show = (entry) => console.log(JSON.stringify(plain(entry), null, 2));
const stop = (message) => {
  console.error(`✗ ${message}`);
  process.exit(1);
};

if (opts["dry-run"]) {
  try {
    show({ version, ...draft() });
  } catch (error) {
    stop(error.message);
  }
} else if (complete(existing)) {
  const entry = save({});
  if (words(text(entry.summary)) > MAX_SUMMARY_WORDS) {
    console.error(`  ⚠ summary >${MAX_SUMMARY_WORDS} words: it renders in a narrow card.`);
  }
  console.log(`✓ changelog.json has the ${version} entry`);
} else {
  let drafted, failure;
  try {
    drafted = draft();
  } catch (error) {
    failure = error.message;
  }
  if (failure && opts.headless) {
    stop(`could not write the ${version} changelog entry, so changelog.json is unchanged: ${failure}\n` +
      `  Write it by hand, then re-run: ${opts.rerun}`);
  }
  // Without a draft, the stub a human fills in: blank, or for a promote the candidates' own notes.
  const fallback = {
    summary: text(candidates.at(-1)?.summary),
    notes: [...new Set(candidates.flatMap((e) => bullets(e.notes)))],
  };
  const source = drafted ?? fallback;
  const kept = bullets(existing?.notes);
  const notes = kept.length ? kept : source.notes;
  const entry = save({ summary: text(existing?.summary) || source.summary, notes: notes.length ? notes : [""] });
  if (opts.headless) {
    console.log(`✓ changelog.json has the AI-written ${version} entry:`);
    show(entry);
  } else if (drafted) {
    show(entry);
    stop(`changelog.json holds an AI draft of the ${version} entry: review and edit it, then re-run: ${opts.rerun}`);
  } else {
    console.error(`! no AI draft: ${failure}`);
    stop(`changelog.json needs the ${version} entry: write its "summary" (${MAX_SUMMARY_WORDS} words at most) ` +
      `and at least one "notes" bullet, both user-facing, then re-run: ${opts.rerun}`);
  }
}
