#!/usr/bin/env node
// Fails on any unit or crate test: proof lives in hyprlayer-e2e's scenarios, the verify skills and the TLA+ models.
// Outside crates/hyprlayer-e2e (and third-party vendor/), no `#[test]`-style attribute, no cfg on `test`, no tests/
// dir, and no *.test / *.spec script anywhere.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";

const EXEMPT = /^(crates\/hyprlayer-e2e|vendor)\//;
const files = execFileSync("git", ["ls-files", "-z", "--cached", "--others", "--exclude-standard"], { encoding: "utf8" })
  .split("\0")
  .filter(Boolean);

const TEST_ATTR = /#\[\s*(?:\w+::)*test\s*[\](]/;

// The bodies of every cfg(...), cfg!(...) and cfg_attr(...), parens balanced, string literals blanked.
function cfgBodies(text) {
  const bodies = [];
  for (const m of text.matchAll(/\bcfg(?:_attr|!)?\s*\(/g)) {
    let depth = 1;
    let i = m.index + m[0].length;
    const start = i;
    while (i < text.length && depth > 0) {
      if (text[i] === "(") depth++;
      else if (text[i] === ")") depth--;
      i++;
    }
    bodies.push({ at: m.index, body: text.slice(start, i - 1).replace(/"(?:[^"\\]|\\.)*"/g, '""') });
  }
  return bodies;
}

const failures = [];
for (const file of files) {
  if (EXEMPT.test(file)) continue;
  if (/(^|\/)tests\//.test(file)) failures.push(`${file}: a tests/ dir`);
  if (/\.(test|spec)\.[cm]?[jt]sx?$/.test(file)) failures.push(`${file}: a unit test file`);
  if (!file.endsWith(".rs")) continue;
  let text;
  try {
    text = readFileSync(file, "utf8");
  } catch {
    continue;
  }
  const lineOf = (at) => text.slice(0, at).split("\n").length;
  text.split("\n").forEach((line, n) => {
    if (TEST_ATTR.test(line)) failures.push(`${file}:${n + 1}: a test attribute`);
  });
  for (const { at, body } of cfgBodies(text)) {
    if (/(?<![\w-])test(?![\w-])/.test(body)) failures.push(`${file}:${lineOf(at)}: a cfg on test`);
  }
}

if (failures.length) {
  console.error(
    "check-no-unit-tests: unit and crate tests are not kept here. Prove a change with an E2E scenario in " +
      "crates/hyprlayer-e2e, a TLA+ rule (.claude/skills/verify-*), or a live verify-hyprlayer check:",
  );
  for (const f of failures) console.error(`  ${f}`);
  process.exit(1);
}
