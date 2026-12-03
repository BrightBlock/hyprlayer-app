import type { ReactNode } from "react";

import { useIsArchiving } from "@/lib/archiving";

import { Spinner } from "./ui";

/** A row some client is archiving: dimmed and inert until the list drops it. */
export const ARCHIVING_ROW = "pointer-events-none opacity-50";

export function ArchivingRow({
  workstreamId,
  className = "",
  children,
}: {
  workstreamId: string;
  className?: string;
  children: ReactNode;
}) {
  const archiving = useIsArchiving(workstreamId);
  return (
    <div className={archiving ? `${className} ${ARCHIVING_ROW}` : className} aria-busy={archiving || undefined}>
      {children}
    </div>
  );
}

/** The spinner in a row's status slot while it archives. */
export function ArchivingMark({ workstreamId, fallback }: { workstreamId: string; fallback: ReactNode }) {
  return useIsArchiving(workstreamId) ? (
    <span title="Archiving" className="flex shrink-0 items-center">
      <Spinner size="xs" />
    </span>
  ) : (
    fallback
  );
}
