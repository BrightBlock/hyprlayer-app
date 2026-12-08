import type { Project } from "@/lib/bindings";
import { isGitProject } from "@/lib/domain/projects";

/** In `SETTINGS_NAV_GROUPS` order. */
export const SETTINGS_SECTIONS = [
  "general",
  "appearance",
  "keyboard",
  "notifications",
  "harnesses",
  "agentControl",
  "goals",
  "git",
  "servers",
  "advanced",
  "binaries",
] as const;

export type SettingsSection = (typeof SETTINGS_SECTIONS)[number];

/** The search for opening Settings from `from`, keeping the git project in view so Agent access shows its Lead. */
export function settingsSearch(
  section: string,
  from: { params: { projectPath?: string }; search: { project?: unknown } },
  projects: readonly Pick<Project, "path" | "source">[],
): { section: string; project: string | undefined } {
  const path = from.params.projectPath ?? from.search.project;
  return { section, project: projects.find((p) => p.path === path && isGitProject(p))?.path };
}

export function parseSettingsSection(raw: unknown): SettingsSection {
  return (SETTINGS_SECTIONS as readonly unknown[]).includes(raw)
    ? (raw as SettingsSection)
    : "general";
}
