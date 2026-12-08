import type { BinaryStatus } from "@/lib/bindings";
import { useRedetectBinaries } from "@/lib/queries";
import { SETTINGS_CARD_DESCRIPTION } from "@/components/SettingsCard";
import { Button, Card } from "@/components/ui";

import { BinaryCard } from "./BinaryCard";
import { SettingsPageHeading } from "./SettingsPageHeading";

export function BinariesSettings({ binaries }: { binaries: BinaryStatus[] }) {
  const redetect = useRedetectBinaries();
  return (
    <>
      <SettingsPageHeading
        title="Tools"
        description="The command-line tools the app runs."
        actions={
          <Button onClick={() => redetect.mutate()} busy={redetect.isPending}>
            Re-detect
          </Button>
        }
      />
      <Card>
        <p className={SETTINGS_CARD_DESCRIPTION}>
          The app searches your shell PATH plus common install locations. Set an explicit path if a
          tool isn't found.
        </p>
        <div className="mt-3 space-y-2">
          {binaries.map((b) => (
            <BinaryCard key={b.kind} status={b} />
          ))}
        </div>
      </Card>
    </>
  );
}
