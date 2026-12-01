#!/usr/bin/env node
// Writes Lucide glyphs from the pinned lucide-react into crates/hyprlayer-ui/assets/icons, so the
// GPUI client draws the webview's exact paths. Usage: node scripts/vendor-lucide.mjs box globe …
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";

const require = createRequire(import.meta.url);
const icons = join(dirname(require.resolve("lucide-react")), "..", "esm", "icons");
const out = new URL("../crates/hyprlayer-ui/assets/icons/", import.meta.url);

const attrs = (props) =>
  Object.entries(props)
    .filter(([k]) => k !== "key")
    .map(([k, v]) => `${k}="${v}"`)
    .join(" ");

for (const name of process.argv.slice(2)) {
  const data = readNode(name);
  const body = data.map(([tag, props]) => `  <${tag} ${attrs(props)} />`).join("\n");
  writeFileSync(
    new URL(`${name}.svg`, out),
    `<svg\n  xmlns="http://www.w3.org/2000/svg"\n  width="24"\n  height="24"\n  viewBox="0 0 24 24"\n  fill="none"\n  stroke="currentColor"\n  stroke-width="2"\n  stroke-linecap="round"\n  stroke-linejoin="round"\n>\n${body}\n</svg>\n`,
  );
  console.log(`${name}.svg`);
}

// lucide-react 1.x keeps the node in a module-private `__iconData`, and importing it needs React.
function readNode(name) {
  const text = readFileSync(join(icons, `${name}.mjs`), "utf8");
  const literal = text.slice(text.indexOf("{", text.indexOf("__iconData")), text.indexOf("};") + 1);
  return Function(`return (${literal})`)().node;
}
