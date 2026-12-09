// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { AppSettings, Harness, LeadSettings as LeadSettingsData } from "@/lib/bindings";
import { queryClient } from "@/lib/queryClient";
import { LeadSettings } from "./LeadSettings";

const ipc = vi.hoisted(() => ({
  setAppSettings: vi.fn(),
  probeClaude: vi.fn(),
  codexProbe: vi.fn(),
  setLeadHarness: vi.fn(),
}));

vi.mock("@/lib/bindings", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/bindings")>();
  return { ...actual, commands: { ...actual.commands, ...ipc } };
});

const ok = <T,>(data: T) => Promise.resolve({ status: "ok" as const, data });

function makeSettings(harness?: Harness | null): AppSettings {
  const lead: LeadSettingsData = {
    enabled: true,
    model: "sonnet",
    effort: null,
    maxLiveChildren: 6,
    rules: [],
    projects: {},
    permissionMode: "auto",
    remoteControl: [],
    projectHarnesses: { "/repo-override": "codex" },
    engineModels: {},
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
      <LeadSettings settings={settings} />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  ipc.setAppSettings.mockImplementation((next: AppSettings) => ok(next));
  ipc.codexProbe.mockReturnValue(ok({ auth: {}, models: [{ id: "gpt-6.2-sol", supportedEfforts: ["high"] }, { id: "other", supportedEfforts: [] }] }));
  ipc.probeClaude.mockReturnValue(ok({ installed: true, version: "1.0.0", models: [] }));
});

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.clearAllMocks();
});

describe("LeadSettings", () => {
  it("shows the Codex catalog and default in the Lead model picker", async () => {
    const settings = makeSettings("codex");
    settings.providers = { codex: { selectedModels: ["gpt-6.2-sol"] } };
    mount(settings);

    const model = await screen.findByRole("button", { name: "Lead model" });
    await waitFor(() => expect(model.textContent).toContain("Default (gpt-6.2-sol)"));
    fireEvent.click(model);
    expect(screen.getByRole("option", { name: "gpt-6.2-sol" })).toBeTruthy();
    expect(screen.queryByRole("option", { name: "other" })).toBeNull();
    expect(screen.queryByRole("option", { name: /sonnet/i })).toBeNull();
  });

  it("saves a Codex pick under codex and leaves Claude's model alone", async () => {
    mount(makeSettings("codex"));

    fireEvent.click(await screen.findByRole("button", { name: "Lead model" }));
    fireEvent.click(await screen.findByRole("option", { name: "gpt-6.2-sol" }));

    await waitFor(() => expect(ipc.setAppSettings).toHaveBeenCalledTimes(1));
    const lead = (ipc.setAppSettings.mock.calls[0][0] as AppSettings).agentControl?.lead;
    expect(lead?.engineModels).toEqual({ codex: { model: "gpt-6.2-sol", effort: null } });
    expect(lead?.model).toBe("sonnet");
  });

  it("gives effort its own row and saves it with the model", async () => {
    const settings = makeSettings("codex");
    settings.providers = { codex: { selectedModels: ["gpt-6.2-sol"] } };
    mount(settings);

    fireEvent.click(await screen.findByRole("button", { name: "Lead effort" }));
    fireEvent.click(await screen.findByRole("option", { name: /high/i }));

    await waitFor(() => expect(ipc.setAppSettings).toHaveBeenCalledTimes(1));
    const lead = (ipc.setAppSettings.mock.calls[0][0] as AppSettings).agentControl?.lead;
    expect(lead?.engineModels?.codex?.effort).toBe("high");
  });

  it("offers no codex model on a server that could not save one", async () => {
    const settings = makeSettings("codex");
    delete settings.agentControl?.lead?.engineModels;
    mount(settings);

    expect(await screen.findByText(/can't save a codex Lead's model/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Lead model" })).toBeNull();
  });

  it("edits the global harness, never a project's override", async () => {
    mount(makeSettings("claude"));
    const group = screen.getByRole("radiogroup", { name: "Lead harness" });
    expect(within(group).getByRole("radio", { name: "Claude" }).getAttribute("aria-checked")).toBe("true");
    fireEvent.click(within(group).getByRole("radio", { name: "Codex" }));
    await waitFor(() => expect(ipc.setAppSettings).toHaveBeenCalledTimes(1));
    expect(ipc.setLeadHarness).not.toHaveBeenCalled();
  });

  it("defaults to Claude when harness is omitted or null", () => {
    const { rerender } = mount(makeSettings(undefined));
    const group = screen.getByRole("radiogroup", { name: "Lead harness" });
    expect(within(group).getByRole("radio", { name: "Claude" }).getAttribute("aria-checked")).toBe("true");
    expect(within(group).getByRole("radio", { name: "Codex" }).getAttribute("aria-checked")).toBe("false");

    rerender(
      <QueryClientProvider client={queryClient}>
        <LeadSettings settings={makeSettings(null)} />
      </QueryClientProvider>,
    );
    expect(within(group).getByRole("radio", { name: "Claude" }).getAttribute("aria-checked")).toBe("true");
    expect(within(group).getByRole("radio", { name: "Codex" }).getAttribute("aria-checked")).toBe("false");
  });

  it("saves the selected engine through set_app_settings without altering project overrides", async () => {
    mount(makeSettings(null));
    const group = screen.getByRole("radiogroup", { name: "Lead harness" });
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
    const group = screen.getByRole("radiogroup", { name: "Lead harness" });
    fireEvent.click(within(group).getByRole("radio", { name: "Codex" }));

    expect(await screen.findByText("Could not save Lead settings.")).toBeTruthy();
    expect(screen.getByText("Check disk permissions and try again.")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Dismiss error" }));
    await waitFor(() => expect(screen.queryByText("Could not save Lead settings.")).toBeNull());
  });
});
