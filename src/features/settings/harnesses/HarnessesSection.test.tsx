// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { AppSettings } from "@/lib/bindings";
import { HarnessesSection, commitShipTab } from "./HarnessesSection";

vi.mock("@/lib/queries", () => {
  const hook = () => ({
    data: undefined,
    isLoading: false,
    isError: false,
    isPending: false,
    error: null,
    mutate: vi.fn(),
    refetch: vi.fn(),
    reset: vi.fn(),
  });
  return {
    useClaudeAuthStatus: hook,
    useClaudeProbe: hook,
    useEditorTargets: hook,
    useSetAppSettings: hook,
    useCodexLoginWithApiKey: hook,
    useCodexLogout: hook,
    useCodexProbe: hook,
    useRedetectBinaries: hook,
    useInstallOpencode: hook,
    useOpencodeAuth: hook,
    useOpencodeSignInMethods: hook,
    useOpencodeCatalog: hook,
    useRefreshOpencodeCatalog: hook,
    useRemoveOpencodeProvider: hook,
    useSetOpencodeDefaultModel: hook,
    useOllamaStatus: hook,
    useSetOllamaDefaultModel: hook,
    useSetOllamaEndpoint: hook,
    useSetOllamaModels: hook,
  };
});

afterEach(cleanup);

function renderSection(defaultHarness?: string) {
  const onOpenGeneral = vi.fn();
  const settings = { providers: { defaultHarness } } as AppSettings;
  render(<HarnessesSection settings={settings} binaries={[]} onOpenGeneral={onOpenGeneral} />);
  const openTab = (name: string | RegExp) => fireEvent.click(screen.getByRole("button", { name }));
  return { onOpenGeneral, openTab };
}

describe("commitShipTab", () => {
  it("follows the default harness and falls back to Claude", () => {
    expect(commitShipTab("codex")).toBe("codex");
    expect(commitShipTab("opencode")).toBe("opencode");
    expect(commitShipTab("ollama")).toBe("ollama");
    expect(commitShipTab(undefined)).toBe("claude");
    expect(commitShipTab("nope")).toBe("claude");
  });
});

describe("HarnessesSection Commit & Ship", () => {
  it("puts the model and effort row on the default harness's tab only", () => {
    const { openTab } = renderSection();
    expect(screen.getByText("Model and effort")).toBeTruthy();
    expect(screen.getByText("For Commit, Ship and review fixes.")).toBeTruthy();
    expect(screen.getByLabelText("Commit and Ship model")).toBeTruthy();
    expect(screen.getByLabelText("Commit and Ship effort")).toBeTruthy();
    expect(screen.queryByText("Runs on your default harness.", { exact: false })).toBeNull();

    openTab(/^Codex/);
    expect(screen.queryByText("Model and effort")).toBeNull();
    expect(screen.queryByLabelText("Codex Commit and Ship model")).toBeNull();
    expect(screen.getByText("Runs on your default harness.", { exact: false })).toBeTruthy();
  });

  it("points other tabs to General, and the link opens it", () => {
    const { onOpenGeneral, openTab } = renderSection("codex");
    expect(screen.queryByLabelText("Commit and Ship model")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Change in General" }));
    expect(onOpenGeneral).toHaveBeenCalledTimes(1);

    openTab(/^Codex/);
    expect(screen.getByText("Model and effort")).toBeTruthy();
    expect(screen.getByLabelText("Codex Commit and Ship model")).toBeTruthy();
    expect(screen.getByLabelText("Codex Commit and Ship effort")).toBeTruthy();
  });

  it("shows a model-only row for Ollama when it is the default", () => {
    const { openTab } = renderSection("ollama");
    openTab("OpenCode");
    expect(screen.queryByLabelText("OpenCode Commit and Ship model")).toBeNull();
    expect(screen.getByRole("button", { name: "Change in General" })).toBeTruthy();

    openTab("Ollama");
    expect(screen.getByText("Model")).toBeTruthy();
    expect(screen.getByLabelText("Ollama Commit and Ship model")).toBeTruthy();
    expect(screen.queryByText("Model and effort")).toBeNull();
  });
});

describe("ClaudeHarnessTab authentication", () => {
  it("names the subscription choice", () => {
    renderSection();
    const choice = screen.getByRole("button", { name: /Claude subscription/ });
    expect(choice.textContent).toContain("Sign in with your Claude plan");
    expect(choice.getAttribute("aria-pressed")).toBe("true");
    expect(screen.queryByText("CLI")).toBeNull();
  });

  it("gives Default effort its own row", () => {
    renderSection();
    expect(screen.getByText("Default effort")).toBeTruthy();
    expect(screen.getByText("Higher is slower and uses more of your plan.")).toBeTruthy();
  });
});
