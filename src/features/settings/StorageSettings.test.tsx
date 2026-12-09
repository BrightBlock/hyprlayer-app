// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { AppSettings } from "@/lib/bindings";
import { StorageSettings } from "./StorageSettings";

const m = vi.hoisted(() => ({
  mutate: vi.fn(),
  open: vi.fn(),
  restartServer: vi.fn(),
  reconnected: [] as (() => void)[],
}));
vi.mock("@/lib/queries", () => ({
  useConnectionStatus: () => ({ data: { state: "connected", host: null } }),
  useSetAppSettings: () => ({ mutate: m.mutate, isError: false }),
}));
vi.mock("@/lib/events", () => ({
  onServerReconnected: (handler: () => void) => {
    m.reconnected.push(handler);
    return () => {};
  },
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: m.open }));
vi.mock("@/features/hosts/serverAutoUpdate", () => ({
  restartServer: m.restartServer,
  useServerAutoUpdate: (select: (s: { updating: boolean }) => unknown) => select({ updating: false }),
}));

const BANNER = /uses the new location once it restarts/;
const DEFAULT_REPOS = "/home/dev/hyprlayer/repos";

function setup(settings: AppSettings) {
  const view = render(<StorageSettings settings={settings} defaultReposRoot={DEFAULT_REPOS} />);
  const resave = (next: AppSettings) =>
    view.rerender(<StorageSettings settings={next} defaultReposRoot={DEFAULT_REPOS} />);
  return { resave };
}

function typeAndBlur(label: string, value: string) {
  const input = screen.getByLabelText(label);
  fireEvent.change(input, { target: { value } });
  fireEvent.blur(input);
}

beforeEach(() => {
  m.restartServer.mockResolvedValue(undefined);
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  // A reconnect forgets what the server started with, so each case records its own.
  m.reconnected.forEach((handler) => handler());
});

describe("StorageSettings", () => {
  it("saves a folder picked with Browse", async () => {
    setup({ worktreeRoot: null, reposRoot: null });
    m.open.mockResolvedValue("/srv/clones");
    fireEvent.click(screen.getAllByRole("button", { name: "Browse" })[1]);
    await waitFor(() =>
      expect(m.mutate).toHaveBeenCalledWith(expect.objectContaining({ reposRoot: "/srv/clones" })),
    );
    expect(screen.getByLabelText("Cloned projects location")).toHaveProperty("value", "/srv/clones");
  });

  it("shows the server's default clone folder while none is set", () => {
    setup({ worktreeRoot: null, reposRoot: null });
    expect(screen.getByLabelText("Cloned projects location")).toHaveProperty("placeholder", DEFAULT_REPOS);
  });

  it("offers a restart once the worktree location changes, and restarts on request", async () => {
    const { resave } = setup({ worktreeRoot: "/a", reposRoot: null });
    expect(screen.queryByText(BANNER)).toBeNull();
    typeAndBlur("Worktree location", "/b");
    expect(m.mutate).toHaveBeenCalledWith(expect.objectContaining({ worktreeRoot: "/b" }));
    resave({ worktreeRoot: "/b", reposRoot: null });
    expect(screen.getByText(BANNER)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Restart server" }));
    await waitFor(() => expect(m.restartServer).toHaveBeenCalledOnce());
  });

  it("drops the banner when the location goes back to the one the server started with", () => {
    const { resave } = setup({ worktreeRoot: null, reposRoot: null });
    resave({ worktreeRoot: "/b", reposRoot: null });
    expect(screen.getByText(BANNER)).toBeTruthy();
    typeAndBlur("Worktree location", "  ");
    expect(m.mutate).toHaveBeenCalledWith(expect.objectContaining({ worktreeRoot: null }));
    resave({ worktreeRoot: null, reposRoot: null });
    expect(screen.queryByText(BANNER)).toBeNull();
  });

  it("does not ask for a restart when only the clone folder changes", () => {
    const { resave } = setup({ worktreeRoot: "/a", reposRoot: null });
    typeAndBlur("Cloned projects location", "/clones");
    expect(m.mutate).toHaveBeenCalledWith(expect.objectContaining({ reposRoot: "/clones" }));
    resave({ worktreeRoot: "/a", reposRoot: "/clones" });
    expect(screen.queryByText(BANNER)).toBeNull();
  });

  it("does not save a field left unchanged", () => {
    setup({ worktreeRoot: "/a", reposRoot: null });
    fireEvent.blur(screen.getByLabelText("Worktree location"));
    expect(m.mutate).not.toHaveBeenCalled();
  });
});
