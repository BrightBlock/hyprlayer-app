import type { ReleaseNotes } from "./bindings";

/** This build's own changelog entry, baked in by Vite, so it needs no network. */
export function bundledReleaseNotes(): ReleaseNotes | null {
  const raw = typeof __RELEASE_NOTES__ === "undefined" ? null : __RELEASE_NOTES__;
  return raw
    ? { version: raw.version, date: raw.date ?? "", summary: raw.summary ?? "", notes: raw.notes ?? [] }
    : null;
}
