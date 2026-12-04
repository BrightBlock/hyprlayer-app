// @vitest-environment jsdom
import { cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { QueryClientProvider } from "@tanstack/react-query";
import { createElement, type ReactNode } from "react";

const cmds = vi.hoisted(() => ({ listRecentRepos: vi.fn() }));
vi.mock("@/lib/bindings", () => ({ commands: cmds }));

import { queryClient } from "@/lib/queryClient";
import { useRecentRepos } from "@/lib/queries";

const wrapper = ({ children }: { children: ReactNode }) =>
  createElement(QueryClientProvider, { client: queryClient }, children);

const REPO = { nameWithOwner: "e2e/aurora", url: "https://github.com/e2e/aurora" };

const answer = (data: unknown[]) =>
  cmds.listRecentRepos.mockResolvedValueOnce({ status: "ok", data });

async function openDiscover() {
  const hook = renderHook(() => useRecentRepos(), { wrapper });
  await waitFor(() => expect(hook.result.current.isFetching).toBe(false));
  return hook;
}

afterEach(() => {
  cleanup();
  queryClient.clear();
  cmds.listRecentRepos.mockReset();
});

describe("useRecentRepos", () => {
  it("reads again on the next open after an empty list", async () => {
    answer([]);
    (await openDiscover()).unmount();

    answer([REPO]);
    const { result } = await openDiscover();
    await waitFor(() => expect(result.current.data).toEqual([REPO]));
  });

  it("serves a listed result from cache on the next open", async () => {
    answer([REPO]);
    (await openDiscover()).unmount();

    const { result } = await openDiscover();
    expect(result.current.data).toEqual([REPO]);
    expect(cmds.listRecentRepos).toHaveBeenCalledTimes(1);
  });
});
