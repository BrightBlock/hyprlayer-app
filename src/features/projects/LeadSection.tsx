import { openPath } from "@tauri-apps/plugin-opener";

import { Button, ErrorNote, SegmentedControl, SettingRow, Toggle } from "@/components/ui";
import type { Harness } from "@/lib/bindings";
import { HARNESSES } from "@/lib/domain/harnessing";
import { effectiveLeadHarness } from "@/lib/domain/leadHarness";
import { errorMessage } from "@/lib/ipc";
import { useBootstrap, useLeads, useSetLeadHarness, useSetLeadRemoteControl } from "@/lib/queries";
import { useToast } from "@/lib/toast";
import { SectionHeading, SettingsSection } from "./settingsSection";

type HarnessChoice = Harness | "default";

const LEAD_CHOICES = HARNESSES.filter((h) => h.key !== "opencode").map((h) => ({
  value: h.key,
  label: h.label,
}));

export function LeadSection({ projectPath }: { projectPath: string }) {
  const settings = useBootstrap().data?.settings;
  const view = useLeads().data?.find((l) => l.projectPath === projectPath);
  const setHarness = useSetLeadHarness();
  const setRemote = useSetLeadRemoteControl();

  const lead = settings?.agentControl?.lead;
  const global = effectiveLeadHarness(lead?.harness);
  const own = lead?.projectHarnesses?.[projectPath];
  const choice: HarnessChoice = own === "claude" || own === "codex" ? own : "default";

  const rulesFile = `${projectPath}/.claude/agents/lead-engineer.md`;
  const openRules = () =>
    void openPath(rulesFile).catch((e) =>
      useToast.getState().show("Couldn't open the file", errorMessage(e), { tone: "bad" }),
    );

  return (
    <SettingsSection>
      <SectionHeading>Lead Engineer</SectionHeading>
      <p className="mt-1.5 text-ui text-ink-dim">Default follows Settings › Lead Engineer.</p>
      {setHarness.isError && <ErrorNote error={setHarness.error} onDismiss={() => setHarness.reset()} />}
      {setRemote.isError && <ErrorNote error={setRemote.error} onDismiss={() => setRemote.reset()} />}
      <div className="divide-y divide-edge/50">
        <SettingRow
          title="Harness"
          control={
            <SegmentedControl<HarnessChoice>
              aria-label="Lead harness"
              value={choice}
              disabled={setHarness.isPending}
              options={[
                { value: "default", label: `Default (${LEAD_CHOICES.find((h) => h.value === global)?.label})` },
                ...LEAD_CHOICES,
              ]}
              onChange={(next) =>
                setHarness.mutate({ projectPath, harness: next === "default" ? null : next })
              }
            />
          }
        >
          Switching keeps the conversation.
        </SettingRow>
        <SettingRow
          title="Remote Control"
          control={
            <Toggle
              aria-label="Remote Control"
              checked={view?.remoteControl ?? false}
              disabled={!view || setRemote.isPending}
              onChange={(enabled) => setRemote.mutate({ projectPath, enabled })}
            />
          }
        >
          Reach this Lead from the Claude app.
        </SettingRow>
        <SettingRow title="Guardrails" control={<Button onClick={openRules}>Open file</Button>}>
          The global rules, plus <span className="font-mono">.claude/agents/lead-engineer.md</span>.
        </SettingRow>
      </div>
    </SettingsSection>
  );
}
