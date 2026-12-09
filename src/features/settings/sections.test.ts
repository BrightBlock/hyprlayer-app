import { describe, expect, it } from "vitest";

import { parseSettingsSection, SETTINGS_SECTIONS } from "./sections";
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

  it("sends the retired Advanced section to CLI agents", () => {
    expect(parseSettingsSection("advanced")).toBe("cliAgents");
  });

  it("treats workshop as a link out, not a section", () => {
    expect(parseSettingsSection("workshop")).toBe("general");
  });
});
