// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const m = vi.hoisted(() => ({
  checkForUpdate: vi.fn(),
  getReleaseNotes: vi.fn(),
  getVersion: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-process", () => ({ relaunch: vi.fn() }));
vi.mock("@tauri-apps/api/app", () => ({ getVersion: m.getVersion }));
vi.mock("@/lib/bindings", () => ({
  commands: { getReleaseNotes: m.getReleaseNotes, checkForUpdate: m.checkForUpdate },
}));
vi.mock("./platform", () => ({ IS_LINUX: false }));

import { CHANGELOG_FALLBACK_URL, showUpdateToast, useUpdate } from "./updater";
import { useToast } from "./toast";

const NOTES = {
  version: "0.9.3",
  date: "2026-12-02",
  summary: "Update notices say what changed.",
  notes: ["One.", "Two.", "Three.", "Four."],
};

const ok = <T,>(data: T) => ({ status: "ok" as const, data });

beforeEach(() => {
  vi.stubEnv("DEV", false);
  useUpdate.setState({ changelog: null, pendingVersion: null });
  useToast.setState({ visible: false, message: "", link: null });
  m.getVersion.mockResolvedValue("0.9.2");
  m.checkForUpdate.mockResolvedValue(ok({ version: "0.9.3", packages: null }));
});

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

describe("the update toast", () => {
  it("waits for a changelog that lands after the update check", async () => {
    m.getReleaseNotes.mockImplementation(() => new Promise((r) => setTimeout(() => r(ok([NOTES])), 30)));
    expect(await useUpdate.getState().checkNow()).toBe("available");
    showUpdateToast();
    const toast = useToast.getState();
    expect(toast.message).toBe("v0.9.3: Update notices say what changed.");
    expect(toast.link?.label).toBe("What’s new");
  });

  it("fetches the final changelog URL itself when the server has none", async () => {
    m.getReleaseNotes.mockResolvedValue(ok([]));
    const fetch = vi.fn().mockResolvedValue(new Response(JSON.stringify({ versions: [NOTES] })));
    vi.stubGlobal("fetch", fetch);
    await useUpdate.getState().checkNow();
    showUpdateToast();
    expect(fetch.mock.calls[0][0]).toBe(CHANGELOG_FALLBACK_URL);
    expect(CHANGELOG_FALLBACK_URL).toMatch(/^https:\/\/www\.hyprlayer\.dev\//);
    expect(useToast.getState().message).toContain("Update notices say what changed.");
  });

  it("falls back when the server can't be reached at all", async () => {
    m.getReleaseNotes.mockRejectedValue(new Error("disconnected"));
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(JSON.stringify({ versions: [NOTES] }))));
    await useUpdate.getState().checkNow();
    showUpdateToast();
    expect(useToast.getState().message).toBe("v0.9.3: Update notices say what changed.");
  });

  it("names just the version when no changelog has its entry", async () => {
    m.getReleaseNotes.mockResolvedValue(ok([]));
    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new TypeError("Load failed")));
    await useUpdate.getState().checkNow();
    showUpdateToast();
    expect(useToast.getState().message).toBe("Hyprlayer v0.9.3 is ready to install.");
    expect(useToast.getState().link).toBeNull();
  });
});
