import type { Harness, LeadView } from "@/lib/bindings";
import { HARNESS_SHORT_LABEL } from "./harnessing";

export const LEAD_HARNESSES: readonly { value: Harness; label: string }[] = [
  { value: "claude", label: HARNESS_SHORT_LABEL.claude },
  { value: "codex", label: HARNESS_SHORT_LABEL.codex },
];

export const LEAD_HARNESS_SWITCH_NOTE =
  "Starts a fresh Lead with context carried over on the next message.";

export function effectiveLeadHarness(harness: Harness | null | undefined): Harness {
  return harness === "codex" ? "codex" : "claude";
}

export function leadViewHarness(view: LeadView): Harness {
  return effectiveLeadHarness(view.harness);
}
