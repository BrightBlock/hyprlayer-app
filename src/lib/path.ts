export function basename(path: string): string {
  return path.split(/[/\\]/).pop() || path;
}

export function toForwardSlashes(path: string): string {
  return path.replace(/\\/g, "/");
}

export function dirname(path: string): string {
  const i = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  return i < 0 ? "" : path.slice(0, i);
}
