// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ScrollableTabStrip } from "./ScrollableTabs";

// How the reveal-on-resize could fail:
// - a narrower viewport leaves the active tab out of view (the gap this closes);
// - a content-only resize (a tab added or closed) yanks the strip back after a chevron scroll;
// - a height-only change of the viewport counts as a width change;
// - the observer's first call, made as it starts watching, scrolls on mount;
// - a strip with no active tab scrolls anyway;
// - the reveal goes to a stale active tab after the active one changed.

let observed: ResizeObserverCallback[] = [];
const scrollIntoView = vi.fn();

class FakeResizeObserver {
  constructor(callback: ResizeObserverCallback) {
    observed.push(callback);
  }
  observe() {}
  unobserve() {}
  disconnect() {}
}

beforeEach(() => {
  observed = [];
  scrollIntoView.mockClear();
  vi.stubGlobal("ResizeObserver", FakeResizeObserver);
  Element.prototype.scrollIntoView = scrollIntoView;
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function strip(activeId: number | null) {
  return (
    <ScrollableTabStrip activeId={activeId}>
      {[1, 2, 3].map((id) => (
        <span key={id} data-tab-id={id}>
          Tab {id}
        </span>
      ))}
    </ScrollableTabStrip>
  );
}

function viewportOf(container: HTMLElement): HTMLElement {
  const el = container.querySelector<HTMLElement>(".overflow-x-auto");
  if (!el) throw new Error("no viewport");
  return el;
}

function size(el: HTMLElement, width: number, height = 28) {
  Object.defineProperty(el, "clientWidth", { configurable: true, value: width });
  Object.defineProperty(el, "clientHeight", { configurable: true, value: height });
}

function resized() {
  act(() => observed.forEach((callback) => callback([], {} as ResizeObserver)));
}

/** Mounts at `width`, then forgets the mount's own reveal. */
function mount(activeId: number | null, width = 518) {
  const view = render(strip(activeId));
  size(viewportOf(view.container), width);
  resized();
  scrollIntoView.mockClear();
  return view;
}

const revealed = () => scrollIntoView.mock.contexts.map((el) => (el as HTMLElement).dataset.tabId);

describe("ScrollableTabStrip", () => {
  it("reveals the active tab when the viewport narrows", () => {
    const { container } = mount(3);
    size(viewportOf(container), 298);
    resized();
    expect(revealed()).toEqual(["3"]);
  });

  it("leaves the strip where it is when only its content resizes", () => {
    mount(3);
    resized();
    expect(scrollIntoView).not.toHaveBeenCalled();
  });

  it("ignores a change of the viewport's height", () => {
    const { container } = mount(3);
    size(viewportOf(container), 518, 40);
    resized();
    expect(scrollIntoView).not.toHaveBeenCalled();
  });

  it("does not scroll on the observer's first call", () => {
    const { container } = render(strip(2));
    size(viewportOf(container), 518);
    scrollIntoView.mockClear();
    resized();
    expect(scrollIntoView).not.toHaveBeenCalled();
  });

  it("scrolls nothing without an active tab", () => {
    const { container } = mount(null);
    size(viewportOf(container), 298);
    resized();
    expect(scrollIntoView).not.toHaveBeenCalled();
  });

  it("reveals the tab active at the time of the resize", () => {
    const { container, rerender } = mount(1);
    rerender(strip(2));
    scrollIntoView.mockClear();
    size(viewportOf(container), 298);
    resized();
    expect(revealed()).toEqual(["2"]);
  });
});
