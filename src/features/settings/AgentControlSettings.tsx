import type { AgentControlSettings as Limits, AppSettings } from "@/lib/bindings";
import type { AgentControlLevel } from "@/lib/domain/agentControl";
import { useSetAppSettings } from "@/lib/queries";
import { SettingsCard } from "@/components/SettingsCard";
import { DropdownSelect, ErrorNote, SettingRow } from "@/components/ui";

import { NumberField } from "./NumberField";
import { SettingsPageHeading } from "./SettingsPageHeading";
import { agentControlSettings, withAgentControl } from "./settingsPatches";

const LEVELS: { value: AgentControlLevel; label: string }[] = [
  { value: "off", label: "Off" },
  { value: "read", label: "Read" },
  { value: "full", label: "Full" },
];

const limit = (n: number) => (Number.isInteger(n) && n >= 1 && n <= 50 ? n : null);

export function AgentControlSettings({ settings }: { settings: AppSettings }) {
  const save = useSetAppSettings();
  const current = agentControlSettings(settings);
  const patch = (next: Partial<Limits>) => save.mutate(withAgentControl(settings, next));

  return (
    <>
      <SettingsPageHeading title="Agent access" description="What agents can do with other agents." />
      {save.isError && <ErrorNote error={save.error} onDismiss={() => save.reset()} />}
      <SettingsCard>
        <div className="divide-y divide-edge/50">
          <SettingRow
            title="Access"
            control={
              <DropdownSelect
                aria-label="Access"
                value={current.level}
                onChange={(v) => {
                  const next = LEVELS.find((l) => l.value === v);
                  if (next) patch({ level: next.value });
                }}
                options={LEVELS}
                className="w-[120px]"
              />
            }
          >
            Read lets agents see other agents. Full also lets them start, message and stop them.
          </SettingRow>
          <SettingRow
            title="Max depth"
            control={
              <NumberField
                label="Max depth"
                value={current.maxDepth}
                parse={limit}
                onCommit={(maxDepth) => patch({ maxDepth })}
              />
            }
          >
            How deep agents can start agents.
          </SettingRow>
          <SettingRow
            title="Max live agents"
            control={
              <NumberField
                label="Max live agents"
                value={current.maxLiveChildren}
                parse={limit}
                onCommit={(maxLiveChildren) => patch({ maxLiveChildren })}
              />
            }
          >
            Agents one agent can run at once.
          </SettingRow>
          <SettingRow
            title="Max message hops"
            control={
              <NumberField
                label="Max message hops"
                value={current.maxAgentHops}
                parse={limit}
                onCommit={(maxAgentHops) => patch({ maxAgentHops })}
              />
            }
          >
            Agent messages in a row before it waits for you.
          </SettingRow>
        </div>
      </SettingsCard>
    </>
  );
}
