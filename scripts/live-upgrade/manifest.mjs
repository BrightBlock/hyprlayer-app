#!/usr/bin/env node
// manifest.mjs <serve dir> <base url> <latest|rc> <version> <mac tarball or -> <win setup or ->
// Writes <serve>/<channel>.json in the published shape (scripts/desktop/publish.sh) and keeps
// <serve>/changelog.json carrying every staged version, newest first.
import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";

const [serve, base, channel, version, macTarball, winSetup] = process.argv.slice(2);

const platform = (name, dir, file) => {
  if (file === "-") return [];
  mkdirSync(join(serve, "artifacts", dir), { recursive: true });
  copyFileSync(file, join(serve, "artifacts", dir, basename(file)));
  return [[name, { signature: readFileSync(`${file}.sig`, "utf8").trim(), url: `${base}/artifacts/${dir}/${basename(file)}` }]];
};

// The summary and the bullet differ, and name the version, so an update offer reads clearly on screen.
const kind = channel === "rc" ? "Dev" : "Stable";
const notes = `Test ${version}: ${kind} build`;
const bullet = `Staging only: ${version} changes nothing a user would see.`;
writeFileSync(
  join(serve, `${channel}.json`),
  JSON.stringify(
    {
      version,
      notes,
      pub_date: new Date().toISOString().replace(/\.\d+Z$/, "Z"),
      platforms: Object.fromEntries([
        ...platform("darwin-aarch64", "mac", macTarball),
        ...platform("windows-x86_64", "win", winSetup),
        // As published: Tauri rejects a manifest with a platform that has no signature string.
        ["linux-x86_64-deb", { signature: "", url: `${base}/artifacts/none.deb` }],
      ]),
    },
    null,
    2,
  ) + "\n",
);

const changelogPath = join(serve, "changelog.json");
const versions = existsSync(changelogPath) ? JSON.parse(readFileSync(changelogPath, "utf8")).versions : [];
const entry = { version, date: new Date().toISOString().slice(0, 10), summary: notes, notes: [bullet] };
writeFileSync(
  changelogPath,
  JSON.stringify({ versions: [entry, ...versions.filter((v) => v.version !== version)] }, null, 2) + "\n",
);
