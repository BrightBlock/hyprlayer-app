// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { queryClient } from "@/lib/queryClient";
import { LeadSection } from "./LeadSection";

const ipc = vi.hoisted(() => ({
  getBootstrap: vi.fn(),
  listLeads: vi.fn(),
  setLeadHarness: vi.fn(),
  setLeadRemoteControl: vi.fn(),
}));

vi.mock("@/lib/bindings", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/bindings")>();
  return { ...actual, commands: { ...actual.commands, ...ipc } };
});

vi.mock("@tauri-apps/plugin-opener", () => ({ openPath: vi.fn(() => Promise.resolve()) }));

const ok = <T,>(data: T) => Promise.resolve({ status: "ok" as const, data });
const PROJECT = "/repo";

function mount() {
  return render(
    <QueryClientProvider client={queryClient}>
      <LeadSection projectPath={PROJECT} />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  ipc.getBootstrap.mockReturnValue(
    ok({
      settings: {
        agentControl: { lead: { harness: "codex", projectHarnesses: { [PROJECT]: "claude" } } },
      },
    }),
  );
  ipc.listLeads.mockReturnValue(ok([{ projectPath: PROJECT, harness: "claude", remoteControl: false }]));
});

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.clearAllMocks();
});

describe("Project settings Lead Engineer section", () => {
  it("names the global harness on Default and marks the project's own choice", async () => {
    mount();
    const group = await screen.findByRole("radiogroup", { name: "Lead harness" });
    expect(await within(group).findByRole("radio", { name: "Default (Codex)" })).toBeTruthy();
    await waitFor(() =>
      expect(within(group).getByRole("radio", { name: "Claude Code" }).getAttribute("aria-checked")).toBe("true"),
    );
  });

  it("clears the project's choice through the same RPC the Lead uses", async () => {
    ipc.setLeadHarness.mockReturnValue(ok({ projectPath: PROJECT, harness: "codex" }));
    mount();
    const group = await screen.findByRole("radiogroup", { name: "Lead harness" });
    fireEvent.click(await within(group).findByRole("radio", { name: "Default (Codex)" }));
    await waitFor(() => expect(ipc.setLeadHarness).toHaveBeenCalledWith(PROJECT, null));
  });

  it("turns Remote Control on for the project", async () => {
    ipc.setLeadRemoteControl.mockReturnValue(ok({ projectPath: PROJECT, remoteControl: true }));
    mount();
    const toggle = await screen.findByRole("switch", { name: "Remote Control" });
    await waitFor(() => expect((toggle as HTMLInputElement).disabled).toBe(false));
    fireEvent.click(toggle);
    await waitFor(() => expect(ipc.setLeadRemoteControl).toHaveBeenCalledWith(PROJECT, true));
  });
});
