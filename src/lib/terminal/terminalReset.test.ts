// @vitest-environment jsdom
// The real xterm, through the sequences that left a terminal unable to paint.
import { describe, expect, it, vi } from "vitest";

// The setup file fakes xterm for every other test.
vi.unmock("@xterm/xterm");
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("@/lib/browser", () => ({ openExternalUrl: vi.fn() }));
vi.mock("@/lib/log", () => ({ log: { info: vi.fn(), warn: vi.fn(), error: vi.fn() } }));

import { createTerminalEngine } from "./terminalEngine";

type Core = {
  rows: number;
  buffer: { active: { viewportY: number; getLine: (y: number) => object | undefined } };
  _core: { buffer: { ydisp: number; ybase: number } };
};

function mounted() {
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
  const write = (data: string) =>
    new Promise<void>((done) => engine.writeFrame(new TextEncoder().encode(data), done));
  return { engine, host, term, write };
}

describe("resetting a visible terminal", () => {
  it("survives the viewport's scroll event arriving before its next frame", async () => {
    const { engine, host, term, write } = mounted();
    await write("line\r\n".repeat(200));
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

describe("resizing around a full-screen program", () => {
  it("keeps a line under every row when the pane shrank before it started", async () => {
    const { engine, term, write } = mounted();
    engine.follow({ cols: 80, rows: 10 });
    await write("\x1b[?1049h" + "line\r\n".repeat(50) + "\x1b[H");
    engine.follow({ cols: 80, rows: 20 });
    await write("\x1b[999;1Hstatus");
    engine.follow({ cols: 80, rows: 30 });
    await write("");

    expect(term.rows).toBe(30);
    // The WebGL renderer dereferences each of these; jsdom's DOM renderer would skip a missing one.
    const screen = term.buffer.active;
    const missing = [...Array(30).keys()].filter((y) => !screen.getLine(screen.viewportY + y));
    expect(missing).toEqual([]);
    engine.dispose();
  });
});
