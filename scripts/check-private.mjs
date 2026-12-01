#!/usr/bin/env node
// Fails when a tracked file's path or text names a private host, user, path or address.
// The specific names come from the untracked hosts.env (scripts/hosts.env.example), so this file leaks none.
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

// A vendor model name in the OpenCode catalog snapshot matches a private stem.
const SKIP = new Set(["crates/hyprlayer-core/src/opencode/opencode_catalog_snapshot.json"]);
const esc = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

const envPath =
  process.env.HL_HOSTS_ENV ?? join(process.env.XDG_CONFIG_HOME ?? join(homedir(), ".config"), "hyprlayer-dev", "hosts.env");
const env = existsSync(envPath)
  ? Object.fromEntries(
      readFileSync(envPath, "utf8")
        .split("\n")
        .map((line) => line.match(/^(HL_[A-Z0-9_]+)=(.*)$/))
        .filter(Boolean)
        .map(([, k, v]) => [k, process.env[k] || v.trim()]),
    )
  : {};

const values = (suffix) => Object.entries(env).filter(([k, v]) => k.endsWith(suffix) && v).map(([, v]) => v);
const hostPatterns = values("_HOST").flatMap((h) => [esc(h), ...(h.includes(".") ? [`\\b${esc(h.split(".")[0])}\\b`] : [])]);
const userPatterns = values("_USER").map((u) => {
  const e = esc(u);
  return `(?<![\\w.-])${e}@|/(home|Users)/${e}\\b|Users\\\\+${e}\\b|-(home|Users)-${e}-`;
});

const patterns = [
  "\\.ts\\.net\\b",
  // Default macOS hostnames embed the owner's name.
  "\\b\\w+(-|'s )macbook(-(pro|air))?\\b",
  "(?<![\\d.])100\\.(6[4-9]|[7-9]\\d|1[01]\\d|12[0-7])\\.\\d{1,3}\\.\\d{1,3}(?![\\d.])",
  ...hostPatterns,
  ...userPatterns,
  ...(env.HL_PRIVATE_PATTERNS ? [env.HL_PRIVATE_PATTERNS] : []),
].map((p) => new RegExp(p, "i"));

const files = execFileSync("git", ["ls-files", "-z"], { encoding: "utf8", maxBuffer: 1 << 28 }).split("\0").filter(Boolean);
const hits = files.flatMap((file) => {
  if (patterns.some((re) => re.test(file))) return [`${file}: path`];
  if (SKIP.has(file) || !existsSync(file)) return [];
  const buf = readFileSync(file);
  if (buf.includes(0)) return [];
  return buf
    .toString("utf8")
    .split("\n")
    .flatMap((line, i) => (patterns.some((re) => re.test(line)) ? [`${file}:${i + 1}`] : []));
});

if (!existsSync(envPath)) console.log(`check-private: ${envPath} missing, so only the generic patterns ran`);
if (hits.length) {
  console.error(`check-private: ${hits.length} line(s) name a private host, user, path or address:\n${hits.join("\n")}`);
  process.exit(1);
}
console.log(`check-private: ${files.length} tracked files clean`);
