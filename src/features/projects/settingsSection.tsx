import type { ReactNode } from "react";

export function SectionHeading({ children }: { children: ReactNode }) {
  return <p className="text-label text-ink-dim">{children}</p>;
}

/** One section of Project settings, shown alone in the dialog's body. */
export function SettingsSection({ children }: { children: ReactNode }) {
  return <section className="shrink-0">{children}</section>;
}
