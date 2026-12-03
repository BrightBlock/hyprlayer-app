/// <reference types="vite/client" />

// Missing from TypeScript's DOM lib.
interface FocusOptions {
  focusVisible?: boolean;
}

interface ImportMetaEnv {
  readonly VITE_PERF_PROBE?: string;
}

/** This build's changelog entry, or null when the changelog has none for its version. */
declare const __RELEASE_NOTES__: {
  version: string;
  date?: string;
  summary?: string;
  notes?: string[];
} | null;
