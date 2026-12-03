import { useEffect, useRef, useState, type RefObject } from "react";
import { getCurrentWebview } from "@tauri-apps/api/webview";

type Point = { x: number; y: number };

/** Only the visible target on top at the point takes a drop, so one drop never reaches two. */
export function dropHits(el: Element | null, pos?: Point): boolean {
  if (!el || !pos) return false;
  const at = document.elementFromPoint(pos.x, pos.y);
  return at !== null && el.contains(at);
}

/** Files dropped from the OS on `ref`; returns whether files are over it now. */
export function useFileDrop(
  ref: RefObject<HTMLElement | null>,
  onDrop: (paths: string[]) => void,
): boolean {
  const [over, setOver] = useState(false);
  const onDropRef = useRef(onDrop);
  onDropRef.current = onDrop;
  useEffect(() => {
    if (!("__TAURI_INTERNALS__" in window)) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void getCurrentWebview()
      .onDragDropEvent((event) => {
        const p = event.payload;
        if (p.type === "enter" || p.type === "over") {
          setOver(dropHits(ref.current, p.position));
        } else if (p.type === "drop") {
          const hit = dropHits(ref.current, p.position);
          setOver(false);
          if (hit && p.paths.length > 0) onDropRef.current(p.paths);
        } else {
          setOver(false);
        }
      })
      .then((un) => {
        if (cancelled) un();
        else unlisten = un;
      });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [ref]);
  return over;
}
