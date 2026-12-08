#!/usr/bin/env node
// report.mjs <results dir>: PASS, FAIL or "not run" per scenario and platform, as a Markdown table, then
// every failed check.
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

const [root] = process.argv.slice(2);
const scenarios = [
  ["1. Tauri 0.9.3 → 0.9.4", ["s1.before", "s1.after"]],
  ["2. Dev opt-in → GPUI rc.1", ["s2.before", "s2.after"]],
  ["3. rc.1 → rc.2", ["s3.after"]],
  ["4. Stable switch → GPUI", ["s4.before", "s4.after"]],
  ["5. Rollback to Tauri 0.9.4", ["s5.after"]],
  ["6. Dev → Stable never downgrades", ["s6.after"]],
];
const platforms = ["mac", "win"];
const load = (platform, step) => {
  const path = join(root, platform, step, "check.json");
  return existsSync(path) ? JSON.parse(readFileSync(path, "utf8")) : null;
};
const verdict = (platform, steps) => {
  const found = steps.map((step) => load(platform, step));
  if (found.some((c) => c?.failed)) return "FAIL";
  return found.every(Boolean) ? "PASS" : "not run";
};

console.log("| Scenario | macOS | Windows |\n|---|---|---|");
for (const [name, steps] of scenarios) console.log(`| ${name} | ${platforms.map((p) => verdict(p, steps)).join(" | ")} |`);
const failures = platforms.flatMap((platform) =>
  scenarios.flatMap(([, steps]) =>
    steps.flatMap((step) =>
      (load(platform, step)?.results ?? []).filter((r) => r.status === "FAIL").map((r) => `- ${platform} ${step}: ${r.name} ${r.detail}`),
    ),
  ),
);
if (failures.length) console.log(`\nFailed checks:\n${failures.join("\n")}`);
