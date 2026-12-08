#!/usr/bin/env node
// The GitHub release body for a desktop release: changelog.json's entry, then how to install each asset.
// Usage: release-notes.mjs <version> [--windows-signed] [asset …]
import { readFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const args = process.argv.slice(2);
const windowsSigned = args.includes("--windows-signed");
const [version, ...assets] = args.filter((arg) => arg !== "--windows-signed");
if (!version) {
  console.error("usage: release-notes.mjs <version> [--windows-signed] [asset …]");
  process.exit(2);
}
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const names = Object.fromEntries(
  readFileSync(join(root, "packaging/desktop/names.env"), "utf8")
    .split("\n")
    .map((line) => line.match(/^([A-Z][A-Z0-9_]*)=(.*)$/))
    .filter(Boolean)
    .map(([, key, value]) => [key, value.replace(/^"(.*)"$/, "$1")]),
);

const entry = JSON.parse(readFileSync(join(root, "changelog.json"), "utf8")).versions?.find(
  (v) => v?.version === version,
);
const summary = entry?.summary?.trim() ?? "";
const notes = (entry?.notes ?? []).map((n) => String(n).trim()).filter(Boolean);
if (!summary && !notes.length) {
  console.error(`✗ changelog.json has no summary or notes for ${version}`);
  process.exit(1);
}
const rc = version.includes("-rc.");

const out = ["## What's new"];
if (summary) out.push("", summary);
if (notes.length) out.push("", ...notes.map((n) => `- ${n}`));
if (rc) {
  out.push(
    "",
    `This is a release candidate. On macOS and Windows it updates to the next stable release; to get ` +
      `release candidates instead, pick the Dev channel in Settings → General → Updates.`,
  );
}

const files = assets.map((a) => basename(a));
const find = (suffix) => files.find((f) => f.endsWith(suffix));
const [dmg, exe, deb, rpm] = [".dmg", "-setup.exe", ".deb", ".rpm"].map(find);
const install = [];
if (dmg) {
  install.push(
    `- **macOS (Apple Silicon)**: open \`${dmg}\` and drag ${names.PRODUCT_NAME} to Applications. ` +
      `It's signed with a Developer ID and notarized by Apple.`,
  );
}
if (exe) {
  const warning = windowsSigned
    ? `It's code-signed. SmartScreen can still warn while the signature is new: ` +
      `choose **More info → Run anyway**.`
    : `It isn't code-signed yet, so SmartScreen shows an "unknown publisher" prompt: ` +
      `choose **More info → Run anyway**.`;
  install.push(`- **Windows (x64)**: run \`${exe}\`. ${warning}`);
}
if (deb || rpm) {
  const ways = [`\`paru -S ${rc ? names.AUR_RC : names.AUR_STABLE}\` (AUR)`];
  if (deb) ways.push(`\`sudo apt install ./${deb}\``);
  if (rpm) ways.push(`\`sudo dnf install ./${rpm}\``);
  install.push(
    `- **Linux (x64)**: ${ways.join(", ")}. It needs Vulkan (Mesa's drivers do) and glibc 2.36 or newer: ` +
      `Debian 12, Ubuntu 24.04, Fedora 37 or later.`,
  );
}
if (install.length) {
  out.push("", "## Install", "", ...install);
  out.push(
    "",
    "macOS and Windows update in the app. Linux installs belong to your package manager, so update " +
      "them the usual way (`paru -Syu`, `apt`, `dnf`).",
  );
}
process.stdout.write(out.join("\n") + "\n");
