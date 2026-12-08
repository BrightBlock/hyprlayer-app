#!/usr/bin/env node
// Rewrites one tracked file for a test variant, stdin to stdout:
//   patch-source.mjs <path> <version> <endpoint-or-empty>
import { readFileSync } from "node:fs";

const [path, version, endpoint] = process.argv.slice(2);
const input = readFileSync(0, "utf8");

const json = (edit) => {
  const value = JSON.parse(input);
  edit(value);
  return JSON.stringify(value, null, 2) + "\n";
};

const must = (pattern, replacement) => {
  if (!pattern.test(input)) throw new Error(`${path}: ${pattern} did not match`);
  return input.replace(pattern, replacement);
};

const patched = {
  "src-tauri/tauri.conf.json": () =>
    json((conf) => {
      conf.version = version;
      // The updater archive and its signature are made after Developer ID signing.
      conf.bundle.createUpdaterArtifacts = false;
      if (endpoint) {
        conf.plugins.updater.endpoints = [endpoint];
        conf.plugins.updater.dangerousInsecureTransportProtocol = true;
      }
    }),
  "package.json": () => json((pkg) => (pkg.version = version)),
  "crates/hyprlayer-desktop/Cargo.toml": () => must(/^version = ".*"$/m, `version = "${version}"`),
  "Cargo.lock": () => must(/(name = "hyprlayer-desktop"\nversion = )".*"/, `$1"${version}"`),
  // A real release has its own entry; without one the app shows no release notes at all.
  "changelog.json": () =>
    json((log) =>
      log.versions.unshift({
        version,
        date: new Date().toISOString().slice(0, 10),
        summary: `Staging notes for ${version}.`,
        notes: [`Only ${version} has this line.`],
      }),
    ),
}[path];

if (!patched) throw new Error(`no patch for ${path}`);
process.stdout.write(patched());
