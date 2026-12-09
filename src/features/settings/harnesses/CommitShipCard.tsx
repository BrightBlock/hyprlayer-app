import type { ReactNode } from "react";

import { SettingsCard } from "@/components/SettingsCard";
import { SettingRow } from "@/components/ui";

export type CommitShipPlacement = {
  isDefault: boolean;
  onOpenGeneral: () => void;
};

export function CommitShipCard({
  placement,
  title = "Model and effort",
  children,
}: {
  placement: CommitShipPlacement;
  title?: string;
  children: ReactNode;
}) {
  if (!placement.isDefault) {
    return (
      <SettingsCard
        title="Commit & Ship"
        description={
          <>
            Runs on your default harness.{" "}
            <button
              type="button"
              onClick={placement.onOpenGeneral}
              className="text-accent hover:underline"
            >
              Change in General
            </button>
          </>
        }
      />
    );
  }
  return (
    <SettingsCard title="Commit & Ship">
      <SettingRow title={title} control={<div className="flex gap-2">{children}</div>}>
        For Commit, Ship and review fixes.
      </SettingRow>
    </SettingsCard>
  );
}
