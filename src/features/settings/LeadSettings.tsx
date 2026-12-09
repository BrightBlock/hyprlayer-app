import { useState } from "react";

import type { AppSettings, Harness, LeadModelSettings } from "@/lib/bindings";
import { effectiveLeadHarness, LEAD_HARNESSES, LEAD_HARNESS_SWITCH_NOTE } from "@/lib/domain/leadHarness";
import { claudeModels, codexEfforts, effortsForModel, modelOptions, resolveCodexModelIds } from "@/lib/domain/models";
import { PERMISSION_MODES } from "@/lib/domain/permissions";
import { useClaudeProbe, useCodexProbe, useSetAppSettings } from "@/lib/queries";
import { Icon } from "@/components/Icon";
import { SettingsCard } from "@/components/SettingsCard";
import {
  Button,
  DropdownSelect,
  ErrorNote,
  IconButton,
  SegmentedControl,
  SettingRow,
  TextArea,
  TextInput,
  Toggle,
} from "@/components/ui";

import { NumberField } from "./NumberField";
import { SettingsPageHeading } from "./SettingsPageHeading";
import { leadModel, leadModelPatch, leadSettings, withLead, type Lead } from "./settingsPatches";

const LEAD_MODES = PERMISSION_MODES.map((p) => ({ value: p.key, label: p.label }));

const limit = (n: number) => (Number.isInteger(n) && n >= 1 && n <= 50 ? n : null);

type Codex = NonNullable<AppSettings["providers"]>["codex"];

export function LeadSettings({ settings }: { settings: AppSettings }) {
  const save = useSetAppSettings();
  const lead = leadSettings(settings);
  const patch = (next: Partial<Lead>) => save.mutate(withLead(settings, next));

  return (
    <>
      <SettingsPageHeading
        title="Lead Engineer"
        description="Defaults for every project. Projects can override them."
      />
      {save.isError && <ErrorNote error={save.error} onDismiss={() => save.reset()} />}
      {lead && (
        <>
          <LeadCard
            lead={lead}
            codex={settings.providers?.codex}
            // A server before 0.9.4 has no per-engine choice: it drops a codex pick and never applies one.
            keepsCodexModel={settings.agentControl?.lead?.engineModels !== undefined}
            onPatch={patch}
          />
          <GuardrailsCard lead={lead} onPatch={patch} />
        </>
      )}
    </>
  );
}

function LeadCard({
  lead,
  codex,
  keepsCodexModel,
  onPatch,
}: {
  lead: Lead;
  codex?: Codex;
  keepsCodexModel: boolean;
  onPatch: (next: Partial<Lead>) => void;
}) {
  const harness = effectiveLeadHarness(lead.harness);
  return (
    <SettingsCard>
      <div className="divide-y divide-edge/50">
        <SettingRow
          title="Start a Lead on every project"
          control={
            <Toggle
              aria-label="Start a Lead on every project"
              checked={lead.enabled}
              onChange={(enabled) => onPatch({ enabled })}
            />
          }
        >
          Off leaves main as a plain workstream.
        </SettingRow>
        <SettingRow
          title="Harness"
          control={
            <SegmentedControl
              aria-label="Lead harness"
              value={harness}
              options={LEAD_HARNESSES}
              onChange={(harness) => onPatch({ harness })}
            />
          }
        >
          {LEAD_HARNESS_SWITCH_NOTE}
        </SettingRow>
        {harness === "codex" && !keepsCodexModel ? (
          <SettingRow title="Model" control={null}>
            This Hyprlayer server can't save a codex Lead's model. Update it from the Hyprlayer server panel.
          </SettingRow>
        ) : (
          <LeadModelRows lead={lead} harness={harness} codex={codex} onPatch={onPatch} />
        )}
        <SettingRow
          title="Permission mode"
          control={
            <DropdownSelect
              aria-label="Lead permission mode"
              value={lead.permissionMode ?? "auto"}
              onChange={(v) => onPatch({ permissionMode: v as Lead["permissionMode"] })}
              options={LEAD_MODES}
              className="w-[180px]"
            />
          }
        >
          Agents it starts never get more than this.
        </SettingRow>
        <SettingRow
          title="Max live agents"
          control={
            <NumberField
              label="Lead max live agents"
              value={lead.maxLiveChildren}
              parse={limit}
              onCommit={(maxLiveChildren) => onPatch({ maxLiveChildren })}
            />
          }
        >
          Agents the Lead can run at once.
        </SettingRow>
      </div>
    </SettingsCard>
  );
}

function LeadModelRows({
  lead,
  harness,
  codex,
  onPatch,
}: {
  lead: Lead;
  harness: Harness;
  codex?: Codex;
  onPatch: (next: Partial<Lead>) => void;
}) {
  const isCodex = harness === "codex";
  const catalog = claudeModels(useClaudeProbe(!isCodex).data?.models);
  const codexCatalog = useCodexProbe(isCodex).data?.models ?? [];
  const configured = leadModel(lead, harness);
  const ids = resolveCodexModelIds(codex?.selectedModels, codexCatalog);
  const defaultId = codex?.defaultModel || codex?.selectedModels?.[0];
  const models = isCodex
    ? [
        { value: "", label: defaultId ? `Default (${defaultId})` : "Default" },
        ...ids.map((id) => ({ value: id, label: id })),
      ]
    : modelOptions(catalog, (m) => m.flag ?? "").filter((o) => !o.disabled);
  const value = configured.model ?? "";
  if (!models.some((o) => o.value === value)) models.push({ value, label: value });
  const selected = catalog.find((m) => (m.flag ?? "") === value);
  const efforts = isCodex
    ? codexEfforts(codexCatalog.find((m) => m.id === (value || defaultId))?.supportedEfforts)
    : selected ? effortsForModel(selected) : [];
  const save = (next: LeadModelSettings) => onPatch(leadModelPatch(lead, harness, { ...configured, ...next }));
  return (
    <>
      <SettingRow
        title="Model"
        control={
          <DropdownSelect
            aria-label="Lead model"
            value={value}
            onChange={(v) => save({ model: v || null, effort: null })}
            options={models}
            className="w-[180px]"
          />
        }
      />
      {efforts.length > 0 && (
        <SettingRow
          title="Effort"
          control={
            <DropdownSelect
              aria-label="Lead effort"
              value={configured.effort ?? ""}
              onChange={(v) => save({ effort: v || null })}
              options={[{ value: "", label: "Default" }, ...efforts.map((e) => ({ value: e.key, label: e.label }))]}
              className="w-[180px]"
            />
          }
        />
      )}
    </>
  );
}

function GuardrailsCard({ lead, onPatch }: { lead: Lead; onPatch: (next: Partial<Lead>) => void }) {
  const [adding, setAdding] = useState(false);
  const setRule = (id: string, enabled: boolean) =>
    onPatch({ rules: lead.rules.map((r) => (r.id === id ? { ...r, enabled } : r)) });

  return (
    <SettingsCard
      title="Guardrails"
      description="Rules the Lead follows and passes to every agent."
      actions={
        <Button size="sm" disabled={adding} onClick={() => setAdding(true)}>
          Add rule
        </Button>
      }
    >
      <div className="divide-y divide-edge/50">
        {lead.rules.map((rule) => (
          <SettingRow
            key={rule.id}
            title={rule.title}
            control={
              <div className="flex items-center gap-1">
                <Toggle aria-label={rule.title} checked={rule.enabled} onChange={(on) => setRule(rule.id, on)} />
                <IconButton
                  aria-label={`Remove ${rule.title}`}
                  onClick={() => onPatch({ rules: lead.rules.filter((r) => r.id !== rule.id) })}
                >
                  <Icon name="trash" size="sm" />
                </IconButton>
              </div>
            }
          >
            {rule.text}
          </SettingRow>
        ))}
        {adding && (
          <RuleDraft
            onCancel={() => setAdding(false)}
            onAdd={(title, text) => {
              onPatch({ rules: [...lead.rules, { id: crypto.randomUUID(), title, text, enabled: true }] });
              setAdding(false);
            }}
          />
        )}
      </div>
    </SettingsCard>
  );
}

function RuleDraft({ onAdd, onCancel }: { onAdd: (title: string, text: string) => void; onCancel: () => void }) {
  const [title, setTitle] = useState("");
  const [text, setText] = useState("");
  const ready = title.trim() !== "" && text.trim() !== "";
  return (
    <div className="space-y-2 py-3.5">
      <TextInput
        aria-label="Rule title"
        placeholder="Title"
        autoFocus
        value={title}
        onChange={(e) => setTitle(e.target.value)}
      />
      <TextArea
        aria-label="Rule text"
        placeholder="What the Lead does, or never does"
        value={text}
        onChange={(e) => setText(e.target.value)}
      />
      <div className="flex justify-end gap-2">
        <Button size="sm" onClick={onCancel}>
          Cancel
        </Button>
        <Button size="sm" variant="primary" disabled={!ready} onClick={() => onAdd(title.trim(), text.trim())}>
          Add
        </Button>
      </div>
    </div>
  );
}
