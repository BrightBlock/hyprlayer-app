// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Payload =
  | { type: "enter"; paths: string[]; position: { x: number; y: number } }
  | { type: "over"; position: { x: number; y: number } }
  | { type: "drop"; paths: string[]; position: { x: number; y: number } }
  | { type: "leave" };

const h = vi.hoisted(() => ({ listeners: [] as Array<(e: { payload: Payload }) => void> }));

vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({
    onDragDropEvent: async (cb: (e: { payload: Payload }) => void) => {
      h.listeners.push(cb);
      return () => h.listeners.splice(h.listeners.indexOf(cb), 1);
    },
  }),
}));

import { useFileDrop } from "./fileDrop";

function Target({ id, onDrop }: { id: string; onDrop: (paths: string[]) => void }) {
  const ref = useRef<HTMLDivElement>(null);
  const over = useFileDrop(ref, onDrop);
  return (
    <div ref={ref} data-testid={id} data-over={over}>
      <span data-testid={`${id}-child`} />
    </div>
  );
}

const at = { x: 10, y: 10 };
const send = (payload: Payload) => act(() => h.listeners.forEach((l) => l({ payload })));
// jsdom has no layout: the element "on top at the point" is whatever this returns.
const onTop = (el: Element | null) => {
  document.elementFromPoint = () => el;
};

describe("a file drop over two targets", () => {
  beforeEach(() => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  });
  afterEach(() => {
    cleanup();
    h.listeners.length = 0;
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  });

  async function mount() {
    const chat = vi.fn();
    const terminal = vi.fn();
    const view = render(
      <>
        <Target id="chat" onDrop={chat} />
        <Target id="terminal" onDrop={terminal} />
      </>,
    );
    await act(async () => {});
    return { chat, terminal, view };
  }

  it("reaches only the one painted on top, through any of its children", async () => {
    const { chat, terminal, view } = await mount();
    onTop(view.getByTestId("terminal-child"));
    send({ type: "enter", paths: ["/a b.png"], position: at });
    expect(view.getByTestId("terminal").dataset.over).toBe("true");
    expect(view.getByTestId("chat").dataset.over).toBe("false");
    send({ type: "drop", paths: ["/a b.png"], position: at });
    expect(terminal).toHaveBeenCalledExactlyOnceWith(["/a b.png"]);
    expect(chat).not.toHaveBeenCalled();
    expect(view.getByTestId("terminal").dataset.over).toBe("false");
  });

  it("reaches neither when something else covers the point, such as a hidden tab's target", async () => {
    const { chat, terminal, view } = await mount();
    onTop(document.body);
    send({ type: "drop", paths: ["/a.png"], position: at });
    onTop(null);
    send({ type: "drop", paths: ["/a.png"], position: at });
    expect(chat).not.toHaveBeenCalled();
    expect(terminal).not.toHaveBeenCalled();
    expect(view.getByTestId("chat").dataset.over).toBe("false");
  });

  it("drops the highlight when the files leave, and ignores a drop of nothing", async () => {
    const { terminal, view } = await mount();
    onTop(view.getByTestId("terminal"));
    send({ type: "over", position: at });
    expect(view.getByTestId("terminal").dataset.over).toBe("true");
    send({ type: "leave" });
    expect(view.getByTestId("terminal").dataset.over).toBe("false");
    send({ type: "drop", paths: [], position: at });
    expect(terminal).not.toHaveBeenCalled();
  });

  it("stops listening once unmounted", async () => {
    const { view } = await mount();
    view.unmount();
    expect(h.listeners).toHaveLength(0);
  });
});
