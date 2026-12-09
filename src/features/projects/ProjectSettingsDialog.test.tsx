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
  it("opens on Storage and shows only the section picked from the list", () => {
    render(<ProjectSettingsDialog projectPath="/repo" onClose={() => {}} />);
    expect(nav()).toBeTruthy();
    expect(entry("Storage").getAttribute("aria-current")).toBe("page");
    expect(screen.queryByText("Scripts body")).toBeNull();

    fireEvent.click(entry("Scripts"));
    expect(screen.getByText("Scripts body")).toBeTruthy();
    expect(screen.queryByText("Lead body")).toBeNull();
    expect(entry("Scripts").getAttribute("aria-current")).toBe("page");
    expect(entry("Storage").getAttribute("aria-current")).toBeNull();

    fireEvent.click(entry("Lead Engineer"));
    expect(screen.getByText("Lead body")).toBeTruthy();
    expect(screen.queryByText("Scripts body")).toBeNull();
  });
});
