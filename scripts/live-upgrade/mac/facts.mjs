#!/usr/bin/env node
// On the Mac: facts.mjs <app> <server status> <test home>, printing the snapshot's facts.json.
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const [app, serverStatus, home] = process.argv.slice(2);
const run = (cmd, args) => {
  const r = spawnSync(cmd, args, { encoding: "utf8" });
  return { ok: r.status === 0, out: `${r.stdout ?? ""}${r.stderr ?? ""}`.trim() };
};

const installed = existsSync(app);
const info = installed
  ? JSON.parse(execFileSync("plutil", ["-convert", "json", "-o", "-", join(app, "Contents/Info.plist")], { encoding: "utf8" }))
  : {};

// A TCC grant is stored against the granted app's designated requirement. The first snapshot's is kept, and
// every later bundle must satisfy it for the grants to carry over.
const requirementFile = join(home, "first-requirement.txt");
const requirement = installed ? run("codesign", ["-d", "-r-", app]).out.match(/designated => (.*)$/m)?.[1] ?? null : null;
if (requirement && !existsSync(requirementFile)) writeFileSync(requirementFile, requirement);
const first = existsSync(requirementFile) ? readFileSync(requirementFile, "utf8") : null;

const processes = execFileSync("ps", ["-axo", "pid=,ppid=,lstart=,command="], { encoding: "utf8" })
  .split("\n")
  .filter((line) => line.includes(`${home}/`) && !line.includes("harness/"))
  .map((line) => {
    const m = line.trim().match(/^(\d+)\s+(\d+)\s+(\w{3}\s+\w{3}\s+\d+\s+[\d:]+\s+\d{4})\s+(.*)$/);
    return m && { pid: Number(m[1]), ppid: Number(m[2]), started: new Date(m[3]).toISOString(), path: m[4] };
  })
  .filter(Boolean);

console.log(
  JSON.stringify(
    {
      platform: "mac",
      takenAt: new Date().toISOString(),
      app,
      version: info.CFBundleShortVersionString ?? null,
      executable: info.CFBundleExecutable ?? null,
      bundleId: info.CFBundleIdentifier ?? null,
      signature: installed
        ? {
            codesign: run("codesign", ["--verify", "--deep", "--strict", app]),
            team: run("codesign", ["-dv", "--verbose=2", app]).out.match(/TeamIdentifier=(.*)$/m)?.[1] ?? null,
            spctl: run("spctl", ["--assess", "--type", "execute", "--verbose", app]),
            stapler: run("xcrun", ["stapler", "validate", app]),
            requirement,
            satisfiesFirstRequirement: first ? run("codesign", ["--verify", `-R=${first}`, app]) : null,
          }
        : null,
      applications: readdirSync(dirname(app)),
      processes,
      serverStatus,
    },
    null,
    2,
  ),
);
