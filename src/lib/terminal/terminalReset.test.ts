// @vitest-environment jsdom
// The real xterm: a restart in place resets a visible terminal that has scrollback.
import { describe, expect, it, vi } from "vitest";

// The setup file fakes xterm for every other test.
vi.unmock("@xterm/xterm");
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("@/lib/browser", () => ({ openExternalUrl: vi.fn() }));
vi.mock("@/lib/log", () => ({ log: { info: vi.fn(), warn: vi.fn(), error: vi.fn() } }));

import { createTerminalEngine } from "./terminalEngine";

type Core = { _core: { buffer: { ydisp: number; ybase: number } } };

describe("resetting a visible terminal", () => {
  it("survives the viewport's scroll event arriving before its next frame", async () => {
    window.matchMedia = vi.fn(() => ({
      matches: false,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    })) as unknown as typeof window.matchMedia;
    HTMLCanvasElement.prototype.getContext = () => null;
    const host = document.createElement("div");
    document.body.append(host);
    const engine = createTerminalEngine({ fontSize: 12, fontFamily: "monospace", theme: {} });
    engine.mount(host);
    const term = (engine as unknown as { term: Core }).term;
    await new Promise<void>((done) => engine.writeFrame(new TextEncoder().encode("line\r\n".repeat(200)), done));
    expect(term._core.buffer.ybase).toBeGreaterThan(0);

    engine.reset();
    const viewport = host.querySelector<HTMLElement>(".xterm-viewport")!;
    // jsdom lays nothing out, and xterm ignores the scroll of an element it takes for hidden.
    Object.defineProperty(viewport, "offsetParent", { get: () => host });
    viewport.dispatchEvent(new Event("scroll"));

    expect(term._core.buffer.ydisp).toBe(0);
    engine.dispose();
  });
});
