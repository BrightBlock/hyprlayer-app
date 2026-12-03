import { readFileSync } from "node:fs";
import { fileURLToPath, URL } from "node:url";

import { configDefaults, defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

const host = process.env.TAURI_DEV_HOST;

// Only this build's entry, so the post-update card needs no network.
function ownReleaseNotes(): unknown {
  const read = (file: string) => JSON.parse(readFileSync(new URL(file, import.meta.url), "utf8"));
  const { version } = read("./package.json");
  return read("./changelog.json").versions?.find((v: { version?: string }) => v.version === version) ?? null;
}

export default defineConfig(async () => ({
  plugins: [react(), tailwindcss()],

  define: {
    __RELEASE_NOTES__: JSON.stringify(ownReleaseNotes()),
  },

  resolve: {
    alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) },
  },

  build: {
    chunkSizeWarningLimit: 700,
  },

  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      ignored: ["**/src-tauri/**", "**/target/**", "**/archived-contexts/**"],
    },
  },

  test: {
    exclude: [...configDefaults.exclude, ".claude/**", "archived-contexts/**"],
    setupFiles: ["./src/test-setup.ts"],
  },
}));
