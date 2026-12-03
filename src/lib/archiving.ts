import { create } from "zustand";

/** Workstreams some client is archiving: an archive can take a minute, and every window shows it. */
export const useArchiving = create<{ ids: ReadonlySet<string> }>(() => ({ ids: new Set() }));

export function setArchiving(id: string, archiving: boolean): void {
  const { ids } = useArchiving.getState();
  if (ids.has(id) === archiving) return;
  const next = new Set(ids);
  if (archiving) next.add(id);
  else next.delete(id);
  useArchiving.setState({ ids: next });
}

/** A reconnect or an event gap may have hidden an archive's end. */
export function forgetArchiving(): void {
  if (useArchiving.getState().ids.size > 0) useArchiving.setState({ ids: new Set() });
}

export function useIsArchiving(id: string): boolean {
  return useArchiving((s) => s.ids.has(id));
}
