// @vitest-environment jsdom
import { cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { focusManager, QueryClientProvider } from "@tanstack/react-query";
import { createElement, type ReactNode } from "react";

const cmds = vi.hoisted(() => ({
  listGithubOwners: vi.fn(),
  githubUsername: vi.fn(),
  claudeAuthStatus: vi.fn(),
  claudeProbe: vi.fn(),
  codexProbe: vi.fn(),
}));
vi.mock("@/lib/bindings", () => ({ commands: cmds }));

import { queryClient } from "@/lib/queryClient";
import {
  useClaudeAuthStatus,
  useClaudeProbe,
  useCodexProbe,
  useGithubOwners,
  useGithubUsername,
} from "@/lib/queries";

const wrapper = ({ children }: { children: ReactNode }) =>
  createElement(QueryClientProvider, { client: queryClient }, children);

const ok = (data: unknown) => ({ status: "ok", data });

function refocus() {
  focusManager.setFocused(false);
  focusManager.setFocused(true);
}

function later(ms: number) {
  const then = Date.now() + ms;
  vi.spyOn(Date, "now").mockReturnValue(then);
}

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.restoreAllMocks();
  vi.resetAllMocks();
  focusManager.setFocused(undefined);
});

describe("answers a sign-in outside the app changes", () => {
  it("reads GitHub owners again on the way back to a signed-out window", async () => {
    cmds.listGithubOwners.mockResolvedValueOnce(ok({ state: "signedOut" }));
    const { result } = renderHook(() => useGithubOwners(), { wrapper });
    await waitFor(() => expect(result.current.data).toEqual([]));

    const owners = [{ login: "e2e", kind: "user" }];
    cmds.listGithubOwners.mockResolvedValueOnce(ok({ state: "ready", owners }));
    refocus();
    await waitFor(() => expect(result.current.data).toEqual(owners));
  });

  it("reads the GitHub login again after an empty answer", async () => {
    cmds.githubUsername.mockResolvedValueOnce(ok(null));
    const { result } = renderHook(() => useGithubUsername(), { wrapper });
    await waitFor(() => expect(result.current.data).toBeNull());

    cmds.githubUsername.mockResolvedValueOnce(ok("e2e"));
    refocus();
    await waitFor(() => expect(result.current.data).toBe("e2e"));
  });

  it.each([
    {
      name: "Claude's account",
      hook: useClaudeAuthStatus,
      command: cmds.claudeAuthStatus,
      signedOut: { connected: false },
      signedIn: { connected: true },
    },
    {
      name: "Claude's models",
      hook: useClaudeProbe,
      command: cmds.claudeProbe,
      signedOut: { models: [] },
      signedIn: { models: [{ displayName: "e2e" }] },
    },
    {
      name: "the Codex probe",
      hook: useCodexProbe,
      command: cmds.codexProbe,
      signedOut: { auth: { method: null }, models: [] },
      signedIn: { auth: { method: "chatgpt" }, models: [] },
    },
  ])("reads $name again soon after a signed-out answer", async (c) => {
    c.command.mockResolvedValueOnce(ok(c.signedOut));
    const { result } = renderHook(() => c.hook(), { wrapper });
    await waitFor(() => expect(result.current.data).toEqual(c.signedOut));

    c.command.mockResolvedValue(ok(c.signedIn));
    later(11_000);
    refocus();
    await waitFor(() => expect(result.current.data).toEqual(c.signedIn));

    later(11_000);
    refocus();
    expect(c.command).toHaveBeenCalledTimes(2);
  });
});
