// @vitest-environment jsdom
import { cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { focusManager, QueryClientProvider } from "@tanstack/react-query";
import { createElement, type ReactNode } from "react";

const cmds = vi.hoisted(() => ({ listGithubOwners: vi.fn(), githubUsername: vi.fn() }));
vi.mock("@/lib/bindings", () => ({ commands: cmds }));

import { queryClient } from "@/lib/queryClient";
import { useGithubOwners, useGithubUsername } from "@/lib/queries";

const wrapper = ({ children }: { children: ReactNode }) =>
  createElement(QueryClientProvider, { client: queryClient }, children);

const ok = (data: unknown) => ({ status: "ok", data });

function refocus() {
  focusManager.setFocused(false);
  focusManager.setFocused(true);
}

afterEach(() => {
  cleanup();
  queryClient.clear();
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
});
