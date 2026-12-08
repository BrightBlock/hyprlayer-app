import { describe, expect, it } from "vitest";

import { parseSettingsSection, SETTINGS_SECTIONS, settingsSearch } from "./sections";
import { SETTINGS_NAV_GROUPS } from "./SettingsNav";

describe("parseSettingsSection", () => {
  it("keeps every real section", () => {
    for (const section of SETTINGS_SECTIONS) expect(parseSettingsSection(section)).toBe(section);
  });

  it("falls back to general for anything else", () => {
    expect(parseSettingsSection(undefined)).toBe("general");
    expect(parseSettingsSection("")).toBe("general");
    expect(parseSettingsSection("nope")).toBe("general");
    expect(parseSettingsSection(3)).toBe("general");
  });

  it("lists the sections in nav order, App then Agents, Projects and Connection", () => {
    const navSections = SETTINGS_NAV_GROUPS.flatMap((group) =>
      group.entries.flatMap((entry) => ("id" in entry ? [entry.id] : [])),
    );
    expect(navSections).toEqual([...SETTINGS_SECTIONS]);
    expect(SETTINGS_NAV_GROUPS.map((group) => group.id)).toEqual(["app", "agents", "projects", "connection"]);
  });

  it("treats workshop as a link out, not a section", () => {
    expect(parseSettingsSection("workshop")).toBe("general");
  });
});

describe("settingsSearch", () => {
  const projects = [
    { path: "/git", source: "clone" as const },
    { path: "/folder", source: "folder" as const },
  ];
  const from = (projectPath?: string, project?: string) => ({ params: { projectPath }, search: { project } });

  it("carries the git project in view, from its route or from Settings itself", () => {
    expect(settingsSearch("agentControl", from("/git"), projects).project).toBe("/git");
    expect(settingsSearch("general", from(undefined, "/git"), projects).project).toBe("/git");
  });

  it("carries no folder or unknown project", () => {
    expect(settingsSearch("agentControl", from("/folder"), projects).project).toBeUndefined();
    expect(settingsSearch("agentControl", from(), projects).project).toBeUndefined();
  });
});
