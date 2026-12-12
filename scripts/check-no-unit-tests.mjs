#!/usr/bin/env node
// Fails on any unit or crate test: proof lives in hyprlayer-e2e's scenarios, the verify skills and the TLA+ models.
// Only crates/hyprlayer-e2e/tests/ (the scenarios) and third-party vendor/ may hold tests; everything else, the
// e2e crate's own src/ included, may not.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname } from "node:path";

const SCENARIOS = /^crates\/hyprlayer-e2e\/tests\//;
const VENDOR = /^vendor\//;
const E2E_MANIFEST = "crates/hyprlayer-e2e/Cargo.toml";

const files = execFileSync("git", ["ls-files", "-z", "--cached", "--others", "--exclude-standard"], { encoding: "utf8" })
  .split("\0")
  .filter(Boolean);
const tracked = new Set(files);

const TEST_PATH = [
  [/(^|\/)(tests|__tests__|benches)\//, "a test dir"],
  [/\.(test|spec)\.[A-Za-z0-9]+$/, "a unit test file"],
  [/(^|\/)test_[^/]*\.py$|_test\.py$/, "a unit test file"],
  [/(^|\/)(vitest|jest)\.(config|workspace)\.[A-Za-z0-9.]+$/, "a test runner config"],
];

// Attributes whose last path segment is one of these are tests, however the path is spelled.
const TEST_ATTRS = new Set(["test", "bench", "rstest", "test_case", "test_matrix", "quickcheck", "wasm_bindgen_test"]);
const TEST_MACROS = /\b(?:proptest|quickcheck)\s*!/g;

// Blanks comments and string/char literals in Rust source, keeping newlines so offsets still map to lines.
function stripRust(src) {
  const blank = (s) => s.replace(/[^\n]/g, " ");
  let out = "";
  let i = 0;
  while (i < src.length) {
    const rest = src.slice(i);
    let m;
    if (rest.startsWith("//")) {
      const end = src.indexOf("\n", i);
      const stop = end < 0 ? src.length : end;
      out += blank(src.slice(i, stop));
      i = stop;
    } else if (rest.startsWith("/*")) {
      let depth = 0;
      let j = i;
      do {
        if (src.startsWith("/*", j)) (depth++, (j += 2));
        else if (src.startsWith("*/", j)) (depth--, (j += 2));
        else j++;
      } while (depth > 0 && j < src.length);
      out += blank(src.slice(i, j));
      i = j;
    } else if ((m = /^b?r(#*)"/.exec(rest))) {
      const close = `"${m[1]}`;
      const end = src.indexOf(close, i + m[0].length);
      const stop = end < 0 ? src.length : end + close.length;
      out += `""${blank(src.slice(i + 2, stop))}`;
      i = stop;
    } else if ((m = /^b?"(?:[^"\\]|\\[\s\S])*"/.exec(rest))) {
      out += `""${blank(m[0].slice(2))}`;
      i += m[0].length;
    } else if ((m = /^b?'(?:\\(?:u\{[0-9a-fA-F]+\}|x[0-9a-fA-F]{2}|.)|[^\\'\n])'/u.exec(rest))) {
      out += `''${blank(m[0].slice(2))}`;
      i += m[0].length;
    } else if ((m = /^(?:r#)?[A-Za-z_][A-Za-z0-9_]*/.exec(rest))) {
      out += m[0];
      i += m[0].length;
    } else {
      out += src[i];
      i++;
    }
  }
  return out;
}

// The text between an opening bracket at `open` and its balanced close.
function balanced(text, open, l, r) {
  let depth = 0;
  for (let i = open; i < text.length; i++) {
    if (text[i] === l) depth++;
    else if (text[i] === r && --depth === 0) return text.slice(open + 1, i);
  }
  return text.slice(open + 1);
}

const segments = (path) =>
  path
    .split("::")
    .map((s) => s.trim().replace(/^r#/, ""))
    .filter(Boolean);

function rustFailures(src) {
  const text = stripRust(src);
  const lineOf = (at) => text.slice(0, at).split("\n").length;
  const found = [];
  for (const m of text.matchAll(/#\s*!?\s*\[/g)) {
    const body = balanced(text, m.index + m[0].length - 1, "[", "]");
    const path = /^\s*((?:::\s*)?(?:r#)?\w+(?:\s*::\s*(?:r#)?\w+)*)/.exec(body);
    const last = path && segments(path[1]).at(-1);
    if (last && TEST_ATTRS.has(last)) found.push([lineOf(m.index), `a #[${last}] attribute`]);
  }
  for (const m of text.matchAll(/\bcfg(?:_attr)?\s*!?\s*\(/g)) {
    const body = balanced(text, m.index + m[0].length - 1, "(", ")");
    if (/(?<![\w-])(?:r#)?test(?![\w-])/.test(body)) found.push([lineOf(m.index), "a cfg on test"]);
  }
  for (const m of text.matchAll(/\buse\b([^;]*);/g)) {
    if (/(?<![\w#])(?:r#)?(?:test|rstest|test_case)(?![\w])/.test(m[1])) {
      found.push([lineOf(m.index), "a use of a test attribute"]);
    }
  }
  for (const m of text.matchAll(TEST_MACROS)) found.push([lineOf(m.index), "a property-test macro"]);
  return found;
}

// Each [section] of a Cargo.toml, by header, with the body under it.
function tomlSections(src) {
  const parts = src.split(/^(\[\[?[^\]\n]+\]\]?)[ \t]*$/m);
  const sections = [];
  for (let i = 1; i < parts.length; i += 2) sections.push({ header: parts[i].trim(), body: parts[i + 1] });
  return sections;
}

function manifestFailures(file, src) {
  const found = [];
  const sections = tomlSections(src);
  if (file !== E2E_MANIFEST && sections.some((s) => /^\[\[(test|bench)\]\]$/.test(s.header))) {
    found.push("a [[test]] or [[bench]] target");
  }
  const lib = sections.find((s) => s.header === "[lib]");
  const hasLib = lib || tracked.has(`${dirname(file)}/src/lib.rs`);
  if (hasLib && !(lib && /^\s*doctest\s*=\s*false\s*$/m.test(lib.body))) found.push("a lib without doctest = false");
  if (sections.some((s) => /\bharness\s*=/.test(s.body) && file !== E2E_MANIFEST)) found.push("a test harness setting");
  return found;
}

function packageFailures(src) {
  const pkg = JSON.parse(src);
  const found = [];
  if (pkg.scripts && Object.keys(pkg.scripts).some((k) => /^test(:|$)/.test(k))) found.push("a test script");
  const deps = { ...pkg.dependencies, ...pkg.devDependencies };
  for (const d of Object.keys(deps)) {
    if (/^(vitest|jest|@vitest\/.*|@jest\/.*|@testing-library\/.*|jsdom|happy-dom)$/.test(d)) found.push(`a ${d} dependency`);
  }
  return found;
}

const failures = [];
for (const file of files) {
  if (SCENARIOS.test(file) || VENDOR.test(file)) continue;
  for (const [re, what] of TEST_PATH) if (re.test(file)) failures.push(`${file}: ${what}`);
  const kind = file.endsWith(".rs")
    ? "rust"
    : /(^|\/)Cargo\.toml$/.test(file)
      ? "manifest"
      : /(^|\/)package\.json$/.test(file)
        ? "package"
        : /(^|\/)vite\.config\.[cm]?[jt]s$/.test(file)
          ? "vite"
          : null;
  if (!kind) continue;
  let src;
  try {
    src = readFileSync(file, "utf8");
  } catch {
    continue;
  }
  if (kind === "rust") for (const [line, what] of rustFailures(src)) failures.push(`${file}:${line}: ${what}`);
  if (kind === "manifest") for (const what of manifestFailures(file, src)) failures.push(`${file}: ${what}`);
  if (kind === "package") for (const what of packageFailures(src)) failures.push(`${file}: ${what}`);
  if (kind === "vite" && /^\s*test\s*:/m.test(src)) failures.push(`${file}: a test block`);
}

if (failures.length) {
  console.error(
    "check-no-unit-tests: unit and crate tests are not kept here. Prove a change with an E2E scenario in " +
      "crates/hyprlayer-e2e/tests, a TLA+ rule (.claude/skills/verify-*), or a live verify-hyprlayer check:",
  );
  for (const f of failures) console.error(`  ${f}`);
  process.exit(1);
}
