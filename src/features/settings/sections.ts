/** In `SETTINGS_NAV_GROUPS` order. */
export const SETTINGS_SECTIONS = [
  "general",
  "appearance",
  "keyboard",
  "notifications",
  "harnesses",
  "lead",
  "agentControl",
  "goals",
  "cliAgents",
  "git",
  "storage",
  "servers",
  "binaries",
  "about",
] as const;

export type SettingsSection = (typeof SETTINGS_SECTIONS)[number];

export function parseSettingsSection(raw: unknown): SettingsSection {
  if ((SETTINGS_SECTIONS as readonly unknown[]).includes(raw)) return raw as SettingsSection;
  return raw === "advanced" ? "cliAgents" : "general";
}
