// Mirrors `hyprlayer_core::storage_path`, which the GPUI page calls directly.

const isSeparator = (c: string) => c === "/" || c === "\\";

/**
 * A storage path the server can use as typed: absolute, `~`, `~/…`, or a Windows drive or
 * UNC path. Blank is the default and also valid. The client cannot see the server's
 * platform, so every form is accepted.
 */
export function isFullPath(raw: string): boolean {
  const path = raw.trim();
  return (
    path === "" ||
    path === "~" ||
    /^~[\\/]/.test(path) ||
    path.startsWith("/") ||
    path.startsWith("\\\\") ||
    /^[A-Za-z]:[\\/]/.test(path)
  );
}

function trimEndSeparators(path: string): string {
  let end = path.length;
  while (end > 0 && isSeparator(path[end - 1])) end--;
  return end === 0 ? path : path.slice(0, end);
}

/**
 * The saved path names the root a running server opened with. `~` is the server's home,
 * which a client cannot see, so `~/rest` matches any root ending in `/rest` and a bare `~`
 * matches any root.
 */
export function namesRoot(saved: string, running: string): boolean {
  const s = trimEndSeparators(saved.trim());
  const r = trimEndSeparators(running.trim());
  if (s === "~") return true;
  if (s.startsWith("~") && isSeparator(s[1] ?? "")) {
    const normal = (p: string) => p.replace(/\\/g, "/");
    const [root, tail] = [normal(r), normal(s.slice(1))];
    return root.length > tail.length && root.endsWith(tail);
  }
  return s === r;
}
