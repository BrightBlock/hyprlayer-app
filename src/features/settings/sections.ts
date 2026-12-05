import type { Project } from "@/lib/bindings";
import { isGitProject } from "@/lib/domain/projects";

export const SETTINGS_SECTIONS = [
  "general",
  "harnesses",
  "git",
  "notifications",
  "goals",
  "agentControl",
  "keyboard",
  "appearance",
  "servers",
  "advanced",
  "binaries",
] as const;

export type SettingsSection = (typeof SETTINGS_SECTIONS)[number];

/** The search for opening Settings from `from`, keeping the git project in view so Agent control shows its Lead. */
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
