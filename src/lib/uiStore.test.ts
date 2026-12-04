// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from "vitest";

import { PROJECT_SIDEBAR_DEFAULT, PROJECT_SIDEBAR_MAX, PROJECT_SIDEBAR_MIN } from "./layout";
import { DIFF_SIDEBAR_MAX, LEAD_DOCK_MAX, LEAD_DOCK_MIN, useUiStore } from "./uiStore";

const KEY = "hyprlayer:ui";

function persisted(): Record<string, unknown> {
  return JSON.parse(localStorage.getItem(KEY) ?? "{}").state ?? {};
}

async function rehydrateWith(state: Record<string, unknown>) {
  localStorage.setItem(KEY, JSON.stringify({ state, version: 1 }));
  await useUiStore.persist.rehydrate();
}

beforeEach(() => {
  localStorage.clear();
  useUiStore.setState({ leadDockWidth: 300, leadPanelHidden: false });
});

describe("projects sidebar width", () => {
  it("clamps to its bounds when set or stored", async () => {
    useUiStore.getState().setSidebarWidth(5000);
    expect(useUiStore.getState().sidebarWidth).toBe(PROJECT_SIDEBAR_MAX);
    await rehydrateWith({ sidebarWidth: 10 });
    expect(useUiStore.getState().sidebarWidth).toBe(PROJECT_SIDEBAR_MIN);
    await rehydrateWith({ sidebarWidth: "wide" });
    expect(useUiStore.getState().sidebarWidth).toBe(PROJECT_SIDEBAR_DEFAULT);
  });

  it("persists across a reload", async () => {
    useUiStore.getState().setSidebarWidth(320);
    expect(persisted()).toMatchObject({ sidebarWidth: 320 });
    const saved = localStorage.getItem(KEY)!;
    useUiStore.setState({ sidebarWidth: PROJECT_SIDEBAR_DEFAULT });
    localStorage.setItem(KEY, saved);
    await useUiStore.persist.rehydrate();
    expect(useUiStore.getState().sidebarWidth).toBe(320);
  });

  it("keeps the diff aside's width too", async () => {
    useUiStore.getState().setDiffWidth(5000);
    expect(persisted()).toMatchObject({ diffWidth: DIFF_SIDEBAR_MAX });
    await rehydrateWith({ diffWidth: 520 });
    expect(useUiStore.getState().diffWidth).toBe(520);
  });
});

describe("Lead panel width", () => {
  it("clamps to its bounds when set", () => {
    useUiStore.getState().setLeadDockWidth(5000);
    expect(useUiStore.getState().leadDockWidth).toBe(LEAD_DOCK_MAX);
    useUiStore.getState().setLeadDockWidth(10);
    expect(useUiStore.getState().leadDockWidth).toBe(LEAD_DOCK_MIN);
  });

  it("persists across a reload", async () => {
    useUiStore.getState().setLeadDockWidth(380);
    expect(persisted()).toMatchObject({ leadDockWidth: 380 });

    const saved = localStorage.getItem(KEY)!;
    useUiStore.setState({ leadDockWidth: 300 });
    localStorage.setItem(KEY, saved);
    await useUiStore.persist.rehydrate();
    expect(useUiStore.getState().leadDockWidth).toBe(380);
  });

  it("clamps a stored width that is out of bounds", async () => {
    await rehydrateWith({ leadDockWidth: 99999 });
    expect(useUiStore.getState().leadDockWidth).toBe(LEAD_DOCK_MAX);
  });

  it("falls back to the default when nothing usable is stored", async () => {
    await rehydrateWith({ leadDockWidth: "wide" });
    expect(useUiStore.getState().leadDockWidth).toBe(300);
  });
});

describe("Lead panel collapse", () => {
  it("persists across a reload and ignores a stored non-boolean", async () => {
    useUiStore.getState().toggleLeadPanel();
    expect(persisted()).toMatchObject({ leadPanelHidden: true });

    await rehydrateWith({ leadPanelHidden: "yes" });
    expect(useUiStore.getState().leadPanelHidden).toBe(false);
  });
});
