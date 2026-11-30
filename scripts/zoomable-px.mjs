#!/usr/bin/env node
// Rewrites `px(..)` lengths in the GPUI crates to `zpx(..)`, which follows the window's zoom
// (ADR-0013 "Zoom"). Rerun after merging a branch that adds `px(..)`; the compiler flags any
// site that needs real `Pixels`, which goes back to `gpui::px` by hand.
//   node scripts/zoomable-px.mjs [file...]
import { readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const ROOTS = ["crates/hyprlayer-ui/src", "crates/hyprlayer-desktop/src"];
// Screen pixels, never zoomed: window geometry, the drive bridge's points, `Popover::offset`,
// the terminal's cell paint (its font size is its own setting) and hit-test points in tests.
const SKIP = [
  "crates/hyprlayer-desktop/src/shell.rs",
  "crates/hyprlayer-desktop/src/drive.rs",
  "crates/hyprlayer-ui/src/scale.rs",
  "crates/hyprlayer-ui/src/popover.rs",
  "crates/hyprlayer-ui/src/terminal/",
  "crates/hyprlayer-ui/src/markdown/tests.rs",
];

const walk = (dir) =>
  readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    return statSync(path).isDirectory() ? walk(path) : path.endsWith(".rs") ? [path] : [];
  });

const files = process.argv.length > 2 ? process.argv.slice(2) : ROOTS.flatMap(walk);
let changed = 0;
for (const file of files) {
  if (SKIP.some((s) => file.startsWith(s))) continue;
  const before = readFileSync(file, "utf8");
  // A bare call, not `.px(` (padding), `gpui::px(` or a `fn px(`.
  let src = before.replace(/(?<![\w.:]|fn )px\(/g, "zpx(");
  if (src === before) continue;
  if (!/(?<![\w.:]|fn )px\(/.test(src)) {
    src = src.replace(/use gpui::\{([^}]*)\};/s, (_, list) => {
      const kept = list
        .split(",")
        .map((s) => s.trim())
        .filter((s) => s && s !== "px");
      return `use gpui::{${kept.join(", ")}};`;
    });
    src = src.replace(/use gpui::px;\n/, "");
  }
  const path = file.startsWith("crates/hyprlayer-ui/") ? "crate::scale::zpx" : "hyprlayer_ui::scale::zpx";
  if (!src.includes(path)) {
    src = src.replace(/^(use gpui::[^;]*;\n)/m, `$1use ${path};\n`);
  }
  writeFileSync(file, src);
  changed += 1;
}
console.log(`zoomable-px: rewrote ${changed} file(s)`);
