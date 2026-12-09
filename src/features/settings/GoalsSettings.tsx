import { useMemo } from "react";

import type { AppSettings, GoalSettings } from "@/lib/bindings";
import { claudeModels, modelOptions } from "@/lib/domain/models";
import { useClaudeProbe, useOpencodeCatalog, useSetAppSettings } from "@/lib/queries";
import { SETTINGS_CARD_DESCRIPTION, SettingsCardTitle } from "@/components/SettingsCard";
import { Card, cx, DropdownSelect, ErrorNote, SettingRow } from "@/components/ui";

import { NumberField } from "./NumberField";
import { SettingsPageHeading } from "./SettingsPageHeading";
import { goalSettings, withGoals } from "./settingsPatches";
import { titleModelFromValue, titleModelGroups, titleModelValue } from "./titleModel";

export function GoalsSettings({ settings }: { settings: AppSettings }) {
  const save = useSetAppSettings();
  const goals = goalSettings(settings);
  const patch = (next: Partial<GoalSettings>) => save.mutate(withGoals(settings, next));

  return (
    <>
      <SettingsPageHeading title="Goals" description="Limits that keep a goal from running away." />
      <Card>
        <SettingsCardTitle className="mb-0">Limits for new goals</SettingsCardTitle>
        <p className={cx("mt-1", SETTINGS_CARD_DESCRIPTION)}>Running goals keep their limits.</p>

        {save.isError && (
          <div className="mt-3">
            <ErrorNote error={save.error} onDismiss={() => save.reset()} />
          </div>
        )}

        <div className="mt-3 divide-y divide-edge/50">
          <SettingRow
            title="Iterations"
            control={
              <NumberField
                label="Iterations"
                value={goals.maxIterations}
                parse={(n) => (Number.isInteger(n) && n >= 1 && n <= 200 ? n : null)}
                onCommit={(maxIterations) => patch({ maxIterations })}
              />
            }
          >
            Rounds before a goal stops for you.
          </SettingRow>
          <SettingRow
            title="Budget ($)"
            control={
              <NumberField
                label="Budget ($)"
                step="0.01"
                value={goals.maxCostUsd ?? 10}
                parse={(n) => (n > 0 ? n : null)}
                onCommit={(maxCostUsd) => patch({ maxCostUsd })}
              />
            }
          >
            For Claude and OpenCode goals.
          </SettingRow>
          <SettingRow
            title="Tokens (Codex)"
            control={
              <NumberField
                label="Tokens (Codex)"
                value={goals.maxTokens}
                wide
                parse={(n) => (Number.isInteger(n) && n > 0 ? n : null)}
                onCommit={(maxTokens) => patch({ maxTokens })}
              />
            }
          >
            New input and output tokens.
          </SettingRow>
          <SettingRow
            title="Active minutes"
            control={
              <NumberField
                label="Active minutes"
                value={goals.maxActiveSecs / 60}
                parse={(n) => (n >= 1 && n <= 2880 ? n : null)}
                onCommit={(minutes) => patch({ maxActiveSecs: Math.round(minutes * 60) })}
              />
            }
          >
            Raise it to resume a stopped goal.
          </SettingRow>
          <SettingRow
            title="Checker model"
            control={<CheckerModelPicker settings={settings} onChange={(evaluatorModel) => patch({ evaluatorModel })} />}
          >
            Judges whether a goal&apos;s condition is met.
          </SettingRow>
        </div>
      </Card>
    </>
  );
}

function CheckerModelPicker({
  settings,
  onChange,
}: {
  settings: AppSettings;
  onChange: (model: string | null) => void;
}) {
  const catalog = useOpencodeCatalog();
  const claudeCatalog = claudeModels(useClaudeProbe().data?.models);
  const pinned = settings.goals?.evaluatorModel ?? null;
  const opencodeNames = useMemo(() => {
    const map = new Map<string, string>();
    for (const p of catalog.data?.providers ?? [])
      for (const m of p.models) map.set(`${p.id}/${m.id}`, m.name);
    return map;
  }, [catalog.data]);
  // The evaluator follows the same default as tab titles (`effective_evaluator_model` in core).
  const groups = titleModelGroups({
    claude: modelOptions(claudeCatalog, (m) => `claude:${m.flag ?? ""}`)
      .filter((o) => !o.disabled)
      .map(({ value, label }) => ({ value, label })),
    codex: settings.providers?.codex?.selectedModels ?? [],
    opencode: (settings.providers?.opencode?.selectedModels ?? []).map((id) => ({
      value: `opencode:${id}`,
      label: opencodeNames.get(id) ?? id,
    })),
    pinned,
    defaultHarness: settings.providers?.defaultHarness,
  });
  return (
    <DropdownSelect
      aria-label="Checker model"
      value={titleModelValue(pinned)}
      onChange={(v) => onChange(titleModelFromValue(v))}
      options={groups.flatMap((g) => g.options.map((o) => ({ ...o, group: g.label || undefined })))}
      className="w-[190px]"
    />
  );
}
