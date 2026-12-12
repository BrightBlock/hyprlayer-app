#!/usr/bin/env node
// Fails when a tracked file's path or text names a private host, user, path or address, a signing identity or
// key, or an email address outside ALLOWED_EMAIL.
// The specific names come from the untracked hosts.env (scripts/hosts.env.example), so this file leaks none.
// Signing and personal values come from config only (docs/RELEASING-desktop.md, "Release configuration").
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

// Case-sensitive: an identity names a person or company, a team id is ten caps and digits with both, and
// App Store Connect key ids are what AuthKey_<id>.p8 is named after.
const secrets = [
  /Developer ID (Application|Installer): [\p{L}\d]/u,
  /\((?=[A-Z0-9]*\d)(?=[A-Z0-9]*[A-Z])[A-Z0-9]{10}\)/,
  /AuthKey_[A-Z0-9]{6,}\.p8/,
];

// A value after its label, as in `APPLE_TEAM_ID=…`, `${APPLE_API_KEY:-…}` or `--issuer …`: the label is
// matched in any case, the value only in the shape Apple issues it.
const SEP = `["'\\s:={(-]+`;
const ID10 = /^(?=[A-Z0-9]*\d)(?=[A-Z0-9]*[A-Z])[A-Z0-9]{10}$/;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const labelled = [
  [new RegExp(`(?:team[_ -]?id(?:entifier)?|apple[_-]team(?:[_-]id)?|development[_-]team)${SEP}([A-Za-z0-9]{10})\\b`, "gi"), ID10],
  [new RegExp(`(?:apple[_-]api[_-]key(?:[_-]id)?|key[_-]id|api[_-]key[_-]id)${SEP}([A-Za-z0-9]{10})\\b`, "gi"), ID10],
  [new RegExp(`(?:apple[_-]api[_-]issuer|issuer(?:[_-]id)?)${SEP}([0-9A-Fa-f-]{36})\\b`, "gi"), UUID],
];
const PLACEHOLDER_UUID = /^0{8}-0{4}-0{4}-0{4}-0{12}$/;
const labelledSecret = (line) =>
  labelled.some(([re, shape]) =>
    [...line.matchAll(re)].some(([, value]) => shape.test(value) && !PLACEHOLDER_UUID.test(value)),
  );

// Key and certificate files never belong in the tree, whatever their contents.
const SECRET_FILE = /(^|\/)AuthKey_[^/]*$|\.(p8|p12|pfx|cer|mobileprovision|keychain(-db)?)$|(^|\/)hyprlayer_updater\.key$/i;

// An address passes when its domain is reserved for examples or private use, it is a no-reply address, or it
// is a service's ssh user or a vendor's commit trailer.
const EMAIL = /[A-Za-z0-9._%+-]+@((?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,})\b/g;
const ALLOWED_DOMAIN = /(^|\.)(example(\.(com|org|net))?|invalid|test|local|lan|localhost|somewhere\.else)$/i;
const ALLOWED_EMAIL = new Set(["aur@aur.archlinux.org", "codex@openai.com", "ghp_abc@github.com"]);
const NOT_AN_ADDRESS = /\.(png|jpe?g|svg|gif|webp|ico)$/i;
const allowedEmail = (address, domain) =>
  ALLOWED_DOMAIN.test(domain) ||
  NOT_AN_ADDRESS.test(domain) ||
  /(^|[.-])no-?reply([.@+-]|$)/i.test(address) ||
  /^-?git@/.test(address) ||
  ALLOWED_EMAIL.has(address.replace(/^-/, ""));
// Vendored code keeps its upstream authors' addresses.
const VENDORED = /^vendor\//;
const personal = (file, line) =>
  secrets.some((re) => re.test(line)) ||
  labelledSecret(line) ||
  (!VENDORED.test(file) && [...line.matchAll(EMAIL)].some(([address, domain]) => !allowedEmail(address, domain)));

const files = execFileSync("git", ["ls-files", "-z"], { encoding: "utf8", maxBuffer: 1 << 28 }).split("\0").filter(Boolean);
const hits = files.flatMap((file) => {
  if (patterns.some((re) => re.test(file))) return [`${file}: path`];
  if (SECRET_FILE.test(file)) return [`${file}: a key or certificate file`];
  if (SKIP.has(file) || !existsSync(file)) return [];
  const buf = readFileSync(file);
  if (buf.includes(0)) return [];
  return buf
    .toString("utf8")
    .split("\n")
    .flatMap((line, i) => (patterns.some((re) => re.test(line)) || personal(file, line) ? [`${file}:${i + 1}`] : []));
});

if (!existsSync(envPath)) console.log(`check-private: ${envPath} missing, so only the generic patterns ran`);
if (hits.length) {
  console.error(`check-private: ${hits.length} line(s) name a private host, user, path, address, signing identity or key:\n${hits.join("\n")}`);
  process.exit(1);
}
console.log(`check-private: ${files.length} tracked files clean`);
