// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { AppSettings, Harness, LeadSettings } from "@/lib/bindings";
import { queryClient } from "@/lib/queryClient";
import { AgentControlSettings } from "./AgentControlSettings";

const ipc = vi.hoisted(() => ({
  setAppSettings: vi.fn(),
  listLeads: vi.fn(),
  probeClaude: vi.fn(),
}));

vi.mock("@/lib/bindings", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/bindings")>();
  return { ...actual, commands: { ...actual.commands, ...ipc } };
});

const ok = <T,>(data: T) => Promise.resolve({ status: "ok" as const, data });

function makeSettings(harness?: Harness | null): AppSettings {
  const lead: LeadSettings = {
    enabled: true,
    model: "sonnet",
    effort: null,
    maxLiveChildren: 6,
    rules: [],
    projects: {},
    permissionMode: "auto",
    remoteControl: [],
    projectHarnesses: { "/repo-override": "codex" },
    ...(harness !== undefined ? { harness } : {}),
  };
  return {
    agentControl: {
      level: "read",
      maxDepth: 2,
      maxLiveChildren: 4,
      maxAgentHops: 6,
      lead,
    },
  };
}

function mount(settings: AppSettings) {
  return render(
    <QueryClientProvider client={queryClient}>
      <AgentControlSettings settings={settings} />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  ipc.setAppSettings.mockImplementation((next: AppSettings) => ok(next));
  ipc.listLeads.mockReturnValue(ok([]));
  ipc.probeClaude.mockReturnValue(ok({ installed: true, version: "1.0.0", models: [] }));
});

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.clearAllMocks();
});

describe("AgentControlSettings Lead engine picker", () => {
  it("defaults to Claude when harness is omitted or null", () => {
    const { rerender } = mount(makeSettings(undefined));
    const group = screen.getByRole("radiogroup", { name: "Lead engine" });
    expect(within(group).getByRole("radio", { name: "Claude" }).getAttribute("aria-checked")).toBe("true");
    expect(within(group).getByRole("radio", { name: "Codex" }).getAttribute("aria-checked")).toBe("false");

    rerender(
      <QueryClientProvider client={queryClient}>
        <AgentControlSettings settings={makeSettings(null)} />
      </QueryClientProvider>,
    );
    expect(within(group).getByRole("radio", { name: "Claude" }).getAttribute("aria-checked")).toBe("true");
    expect(within(group).getByRole("radio", { name: "Codex" }).getAttribute("aria-checked")).toBe("false");
  });

  it("saves the selected engine through set_app_settings without altering project overrides", async () => {
    mount(makeSettings(null));
    const group = screen.getByRole("radiogroup", { name: "Lead engine" });
    fireEvent.click(within(group).getByRole("radio", { name: "Codex" }));

    await waitFor(() => expect(ipc.setAppSettings).toHaveBeenCalledTimes(1));
    const saved = ipc.setAppSettings.mock.calls[0][0] as AppSettings;
    expect(saved.agentControl?.lead?.harness).toBe("codex");
    expect(saved.agentControl?.lead?.projectHarnesses).toEqual({ "/repo-override": "codex" });
    expect(saved.agentControl?.lead?.model).toBe("sonnet");
    expect(saved.agentControl?.lead?.maxLiveChildren).toBe(6);
  });

  it("shows a clear inline error with remedy in the Lead card when saving fails", async () => {
    ipc.setAppSettings.mockResolvedValue({
      status: "error",
      error: {
        code: "settings_write_failed",
        message: "Could not save Lead settings.",
        remedy: "Check disk permissions and try again.",
      },
    });
    mount(makeSettings("claude"));
    const group = screen.getByRole("radiogroup", { name: "Lead engine" });
    fireEvent.click(within(group).getByRole("radio", { name: "Codex" }));

    expect(await screen.findByText("Could not save Lead settings.")).toBeTruthy();
    expect(screen.getByText("Check disk permissions and try again.")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Dismiss error" }));
    await waitFor(() => expect(screen.queryByText("Could not save Lead settings.")).toBeNull());
  });
});
