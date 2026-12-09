import type {
  AgentControlSettings,
  AppSettings,
  GoalSettings,
  GuardrailRule,
  Harness,
  LeadModelSettings,
  LeadSettings,
} from "@/lib/bindings";

// The server's own defaults (crates/hyprlayer-core/src/settings.rs) for slices a fresh profile omits.
export function quickSettings(s: AppSettings) {
  return {
    defaultHarness: s.providers?.defaultHarness ?? "claude",
    notify: s.notifications?.enabled ?? true,
    confirmQuit: s.quit?.confirm ?? true,
  };
}

export function withDefaultHarness(s: AppSettings, key: string): AppSettings {
  return { ...s, providers: { ...(s.providers ?? {}), defaultHarness: key } };
}

export function withNotify(s: AppSettings, enabled: boolean): AppSettings {
  return { ...s, notifications: { enabled, sound: s.notifications?.sound ?? true } };
}

export function withConfirmQuit(s: AppSettings, confirm: boolean): AppSettings {
  return { ...s, quit: { ...(s.quit ?? {}), confirm } };
}

export function goalSettings(s: AppSettings): Required<GoalSettings> {
  const g = s.goals ?? {};
  return {
    maxIterations: g.maxIterations ?? 10,
    maxCostUsd: g.maxCostUsd ?? 10,
    maxTokens: g.maxTokens ?? 2_000_000,
    maxActiveSecs: g.maxActiveSecs ?? 3600,
    evaluatorModel: g.evaluatorModel ?? null,
  };
}

export function withGoals(s: AppSettings, next: Partial<GoalSettings>): AppSettings {
  return { ...s, goals: { ...goalSettings(s), ...next } };
}

export function agentControlSettings(s: AppSettings) {
  const a = s.agentControl ?? {};
  return {
    level: a.level ?? "full",
    maxDepth: a.maxDepth ?? 2,
    maxLiveChildren: a.maxLiveChildren ?? 4,
    maxAgentHops: a.maxAgentHops ?? 6,
    lead: a.lead,
  };
}

export function withAgentControl(s: AppSettings, next: Partial<AgentControlSettings>): AppSettings {
  return { ...s, agentControl: { ...agentControlSettings(s), ...next } };
}

export type Lead = Required<Omit<LeadSettings, "rules">> & { rules: Required<GuardrailRule>[] };

// `null` when the server predates the Lead: it would drop any change to it.
export function leadSettings(s: AppSettings): Lead | null {
  const l = s.agentControl?.lead;
  if (!l) return null;
  return {
    enabled: l.enabled ?? true,
    harness: l.harness ?? null,
    projectHarnesses: l.projectHarnesses ?? {},
    model: l.model ?? null,
    effort: l.effort ?? null,
    engineModels: l.engineModels ?? {},
    maxLiveChildren: l.maxLiveChildren ?? 6,
    rules: (l.rules ?? []).map((r) => ({
      id: r.id ?? "",
      title: r.title ?? "",
      text: r.text ?? "",
      enabled: r.enabled ?? true,
    })),
    projects: l.projects ?? {},
    permissionMode: l.permissionMode ?? null,
    remoteControl: l.remoteControl ?? [],
  };
}

export function leadModel(lead: Lead, harness: Harness): LeadModelSettings {
  const legacy = harness === "claude" ? { model: lead.model, effort: lead.effort } : {};
  return lead.engineModels[harness] ?? legacy;
}

// A server that predates `engineModels` reads claude's choice from `model` and `effort`.
export function leadModelPatch(lead: Lead, harness: Harness, chosen: LeadModelSettings): Partial<Lead> {
  const engineModels = { ...lead.engineModels, [harness]: chosen };
  return harness === "claude"
    ? { engineModels, model: chosen.model ?? null, effort: chosen.effort ?? null }
    : { engineModels };
}

export function withLead(s: AppSettings, next: Partial<Lead>): AppSettings {
  const lead = leadSettings(s);
  return lead ? withAgentControl(s, { lead: { ...lead, ...next } }) : s;
}
