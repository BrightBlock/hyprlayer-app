#!/usr/bin/env node
// Tauri's scripts/release.sh still calls this; the check is `cargo xtask check-server-compat`.
import { spawnSync } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const { status } = spawnSync("cargo", ["xtask", "check-server-compat", ...process.argv.slice(2)], { cwd: root, stdio: "inherit" });
process.exit(status ?? 1);
