// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const m = vi.hoisted(() => ({
  linux: false,
  bundled: null as null | { version: string; date: string; summary: string; notes: string[] },
  checkForUpdate: vi.fn(),
  setReleaseChannel: vi.fn(),
  installUpdate: vi.fn(),
  getReleaseNotes: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-process", () => ({ relaunch: vi.fn() }));
vi.mock("@/lib/releaseNotes", () => ({ bundledReleaseNotes: () => m.bundled }));
vi.mock("@tauri-apps/api/app", () => ({ getVersion: () => Promise.resolve("0.9.4") }));
vi.mock("@/lib/bindings", () => ({
  commands: {
    checkForUpdate: m.checkForUpdate,
    setReleaseChannel: m.setReleaseChannel,
    installUpdate: m.installUpdate,
    getReleaseNotes: m.getReleaseNotes,
  },
}));
vi.mock("@/lib/platform", async (original) => ({
  ...(await original<typeof import("@/lib/platform")>()),
  get IS_LINUX() {
    return m.linux;
  },
}));

import { dismissReleaseNotes, seeAllReleaseNotes } from "@/features/tour/releaseNotes";
import { useReleaseNotesStore } from "@/lib/releaseNotesSeen";
import { useUpdate } from "@/lib/updater";

import { UpdatesCard } from "./updates";

const ok = <T,>(data: T) => ({ status: "ok" as const, data });
const note = (version: string) => ({ version, date: "2026-12-07", summary: "", notes: [] });

beforeEach(() => {
  vi.stubEnv("DEV", false);
  m.linux = false;
  m.bundled = null;
  m.setReleaseChannel.mockResolvedValue(ok(null));
  m.checkForUpdate.mockResolvedValue(ok(null));
  m.getReleaseNotes.mockResolvedValue(ok([note("0.9.4")]));
  useUpdate.setState({ channel: "stable", pendingVersion: null, packages: null, changelog: null, installing: null });
});

afterEach(() => {
  cleanup();
  vi.unstubAllEnvs();
  vi.clearAllMocks();
});

const picker = () => screen.getByRole("button", { name: "Release channel" });

function choose(name: "Stable" | "Dev") {
  fireEvent.click(picker());
  fireEvent.click(screen.getByRole("option", { name }));
}

describe("the update channel picker", () => {
  it("saves Dev as rc and offers what the check then finds", async () => {
    m.checkForUpdate.mockResolvedValue(ok({ version: "0.10.0-rc.1", packages: null }));
    render(<UpdatesCard />);
    choose("Dev");
    await screen.findByText("0.10.0-rc.1 available");
    expect(m.setReleaseChannel).toHaveBeenCalledWith("rc");
    expect(picker().textContent).toContain("Dev");
  });

  it("drops the Dev offer on the way back to Stable", async () => {
    useUpdate.setState({ channel: "rc", pendingVersion: "0.10.0-rc.1" });
    render(<UpdatesCard />);
    choose("Stable");
    await screen.findByText(/Up to date/);
    expect(useUpdate.getState().pendingVersion).toBeNull();
    await useUpdate.getState().install();
    expect(m.installUpdate).not.toHaveBeenCalled();
  });

  it("ignores a Dev check that answers after the switch to Stable", async () => {
    let answer!: (value: unknown) => void;
    m.checkForUpdate.mockReturnValueOnce(new Promise((resolve) => (answer = resolve)));
    useUpdate.setState({ channel: "rc" });
    const late = useUpdate.getState().checkNow();
    await useUpdate.getState().setChannel("stable");
    answer(ok({ version: "0.10.0-rc.1", packages: null }));
    await late;
    expect(useUpdate.getState().pendingVersion).toBeNull();
  });

});

describe("this version's notes, beside the What's new card", () => {
  const entry = { version: "0.9.4", date: "", summary: "Dev channel", notes: ["a"] };
  const block = () => screen.queryByText("What’s new in v0.9.4");

  beforeEach(() => {
    m.bundled = entry;
    useReleaseNotesStore.setState({ seenVersion: "0.9.3", open: entry, reveal: null, dismissed: null });
  });

  it("stay away while the card is open and after it is closed", () => {
    render(<UpdatesCard />);
    expect(block()).toBeNull();
    act(() => dismissReleaseNotes());
    expect(block()).toBeNull();
  });

  it("open from the version card's link once they have been seen", () => {
    useReleaseNotesStore.setState({ seenVersion: "0.9.4", open: null });
    render(<UpdatesCard />);
    expect(block()).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "What’s new in this version" }));
    expect(block()).not.toBeNull();
  });

  it("show when the card sends the reader here", () => {
    render(<UpdatesCard />);
    act(() => seeAllReleaseNotes());
    expect(block()).not.toBeNull();
  });
});

describe("on Linux", () => {
  // `CAN_SELF_INSTALL` is fixed when the updater module loads.
  async function load() {
    m.linux = true;
    vi.resetModules();
    const { useUpdate } = await import("@/lib/updater");
    const { UpdatesCard } = await import("./updates");
    return { useUpdate, UpdatesCard };
  }

  it("names the Dev packages", async () => {
    const { useUpdate, UpdatesCard } = await load();
    const packages = { aur: "paru -S hyprlayer-desktop-rc-bin", deb: "curl -fLO https://x/a.deb", rpm: null };
    m.checkForUpdate.mockResolvedValue(ok({ version: "0.10.0-rc.1", packages }));
    await useUpdate.getState().checkNow();
    render(<UpdatesCard />);
    expect(screen.getByText(packages.aur)).toBeTruthy();
    expect(screen.getByText(packages.deb)).toBeTruthy();
    expect(screen.queryByText("Fedora / RHEL")).toBeNull();
    expect(screen.queryByRole("button", { name: "Update & restart" })).toBeNull();
  });

  it("finds the newest stable under a pre-release in the changelog", async () => {
    const { useUpdate } = await load();
    m.getReleaseNotes.mockResolvedValue(ok([note("0.10.0-rc.1"), note("0.9.5")]));
    expect(await useUpdate.getState().checkNow()).toBe("available");
    expect(useUpdate.getState().pendingVersion).toBe("0.9.5");
  });

  it("spells the 0.10.0 package names when only the changelog announced it", async () => {
    const { useUpdate, UpdatesCard } = await load();
    m.getReleaseNotes.mockResolvedValue(ok([note("0.10.0")]));
    await useUpdate.getState().checkNow();
    render(<UpdatesCard />);
    expect(screen.getByText("sudo apt install ./hyprlayer-desktop_0.10.0_amd64.deb")).toBeTruthy();
    expect(screen.getByText("sudo dnf upgrade ./hyprlayer-desktop-0.10.0.x86_64.rpm")).toBeTruthy();
  });
});
