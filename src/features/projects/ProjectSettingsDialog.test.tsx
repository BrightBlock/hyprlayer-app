// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ProjectSettingsDialog } from "./ProjectSettingsDialog";

vi.mock("@/lib/queries", () => {
  const query = (data: unknown) => ({
    data,
    isLoading: false,
    isError: false,
    isFetching: false,
  });
  const mutation = () => ({
    mutate: vi.fn(),
    isPending: false,
    error: null,
    reset: vi.fn(),
  });
  return {
    useProjectDetail: () =>
      query({
        project: {
          mappedName: "demo",
          path: "/repo",
          profile: null,
          source: "git",
        },
        storage: null,
        thoughtsRoot: null,
      }),
    useBackendHealth: () => ({ ...query({ checks: [] }), refetch: vi.fn() }),
    useWorktreeFiles: () => query([]),
    useSetWorktreeFiles: mutation,
    useBranchPrefixes: () => query({ repo: [], effective: [], source: "default" }),
    useSetBranchPrefixes: mutation,
  };
});

vi.mock("./LeadSection", () => ({ LeadSection: () => <div>Lead body</div> }));
vi.mock("./ScriptsCard", () => ({
  ScriptsCard: () => <div>Scripts body</div>,
}));

afterEach(() => {
  cleanup();
});

const nav = () => screen.getByRole("navigation", { name: "Sections" });
const entry = (name: string) => screen.getByRole("button", { name });

describe("Project settings section list", () => {
  it("lists Scripts first and Backend health last, and opens on Scripts", () => {
    render(<ProjectSettingsDialog projectPath="/repo" onClose={() => {}} />);
    const labels = Array.from(nav().querySelectorAll("button")).map((b) => b.textContent);
    expect(labels).toEqual([
      "Scripts",
      "Lead Engineer",
      "Worktree files",
      "Branch types",
      "Backend health",
    ]);
    expect(entry("Scripts").getAttribute("aria-current")).toBe("page");
    expect(screen.getByText("Scripts body")).toBeTruthy();
  });

  it("shows only the section picked from the list", () => {
    render(<ProjectSettingsDialog projectPath="/repo" onClose={() => {}} />);
    fireEvent.click(entry("Backend health"));
    expect(screen.queryByText("Scripts body")).toBeNull();
    expect(entry("Backend health").getAttribute("aria-current")).toBe("page");
    expect(entry("Scripts").getAttribute("aria-current")).toBeNull();

    fireEvent.click(entry("Lead Engineer"));
    expect(screen.getByText("Lead body")).toBeTruthy();
    expect(screen.queryByText("Scripts body")).toBeNull();
  });
});
