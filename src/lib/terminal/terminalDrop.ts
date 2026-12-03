import type { RefObject } from "react";

import { commands } from "@/lib/bindings";
import { useFileDrop } from "@/lib/fileDrop";
import { errorMessage, unwrap } from "@/lib/ipc";
import { useToast } from "@/lib/toast";
import type { TerminalEngine } from "./terminalEngine";

/** Dropped files paste their paths, as any terminal's do; a remote server gets copies first. */
export function useTerminalDrop(
  ref: RefObject<HTMLElement | null>,
  engineRef: RefObject<TerminalEngine | null>,
  workstreamId: string,
): boolean {
  return useFileDrop(ref, (paths) => {
    unwrap(commands.terminalStageDrop(workstreamId, paths)).then(
      (text) => engineRef.current?.paste(text),
      (e: unknown) =>
        useToast.getState().show("Couldn't drop the files", errorMessage(e), { tone: "bad" }),
    );
  });
}
