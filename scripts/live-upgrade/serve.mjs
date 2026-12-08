#!/usr/bin/env node
// The staging update server: serve.mjs <dir> <port>. Loopback only; the test machines reach it through
// ssh reverse tunnels. Each request is logged, which is the evidence of what an app asked for.
import { createReadStream, statSync } from "node:fs";
import { createServer } from "node:http";
import { join, normalize } from "node:path";

const [root, port] = process.argv.slice(2);

createServer((req, res) => {
  const path = normalize(decodeURIComponent(new URL(req.url, "http://staging").pathname));
  const stat = (() => {
    try {
      return statSync(join(root, path));
    } catch {
      return null;
    }
  })();
  const status = stat?.isFile() ? 200 : 404;
  console.log(`${new Date().toISOString()} ${req.method} ${path} ${status} ${req.headers["user-agent"] ?? "-"}`);
  if (status === 404) return void res.writeHead(404, { "content-length": 0 }).end();
  res.writeHead(200, {
    "content-length": stat.size,
    "content-type": path.endsWith(".json") ? "application/json" : "application/octet-stream",
    "cache-control": "no-store",
    // The Tauri webview's changelog fetch is cross-origin.
    "access-control-allow-origin": "*",
  });
  if (req.method === "HEAD") return void res.end();
  createReadStream(join(root, path)).pipe(res);
}).listen(Number(port), "127.0.0.1");
