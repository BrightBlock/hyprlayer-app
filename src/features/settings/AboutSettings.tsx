import type { Bootstrap } from "@/lib/bindings";
import { copyDiagnostics, revealLogs } from "@/lib/diagnostics";
import { SettingsCard } from "@/components/SettingsCard";
import { Button, SettingRow } from "@/components/ui";

import { HyprlayerCard } from "./HyprlayerCard";
import { SettingsPageHeading } from "./SettingsPageHeading";
import { UpdatesCard } from "./updates";

export function AboutSettings({ data }: { data: Bootstrap }) {
  return (
    <>
      <SettingsPageHeading title="About" description="Version, updates and diagnostics." />
      <UpdatesCard />
      <HyprlayerCard data={data} />
      <SettingsCard title="Logs and diagnostics" description="Diagnostics hide your home folder’s path.">
        <SettingRow
          title="Logs"
          control={
            <div className="flex gap-2">
              <Button onClick={revealLogs}>Reveal logs</Button>
              <Button onClick={() => void copyDiagnostics()}>Copy diagnostics</Button>
            </div>
          }
        />
      </SettingsCard>
    </>
  );
}
