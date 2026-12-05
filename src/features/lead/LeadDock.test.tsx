// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { Harness, LeadView } from "@/lib/bindings";
import { queryClient } from "@/lib/queryClient";
import type { ProjectLead } from "./lead";
import { LeadDock } from "./LeadDock";

const ipc = vi.hoisted(() => ({
  messageLead: vi.fn(),
  listActiveSessions: vi.fn(),
  listWorkstreamSessions: vi.fn(),
  setLeadRemoteControl: vi.fn(),
}));
vi.mock("@/lib/bindings", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/bindings")>();
  return { ...actual, commands: { ...actual.commands, ...ipc } };
});
vi.mock("./lead", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./lead")>()),
  useFollowLead: () => {},
}));
vi.mock("./LeadSplit", () => ({ LeadDockSplit: ({ children }: { children: unknown }) => children }));

const ok = <T,>(data: T) => Promise.resolve({ status: "ok" as const, data });

const view = (
  sessionId: string | null,
  summary: string | null = null,
  harness?: Harness,
  projectPath = "/repo",
): LeadView => ({
  projectPath,
  workstreamId: "main",
  sessionId,
  driving: [],
  liveChildren: 0,
  projectRules: null,
  remoteControl: false,
  remoteControlUrl: null,
  summary,
  ...(harness !== undefined ? { harness } : {}),
});

const lead = (v: LeadView) => ({ view: v, settings: {} }) as unknown as ProjectLead;

/** ProjectPipeline's wiring: expanded only with a session, saved on expand and minimize. */
function Board({
  v,
  onExpand,
  onMinimize,
}: {
  v: LeadView;
  onExpand: () => void;
  onMinimize: () => void;
}) {
  const [saved, setSaved] = useState(false);
  return (
    <div className="relative">
      <LeadDock
        lead={lead(v)}
        ask={null}
        expanded={saved && !!v.sessionId}
        chat={<div>lead chat</div>}
        views={[]}
        onExpand={() => {
          onExpand();
          if (v.sessionId) setSaved(true);
        }}
        onMinimize={() => {
          onMinimize();
          setSaved(false);
        }}
      />
    </div>
  );
}

const send = (text: string) => {
  fireEvent.change(screen.getByLabelText("Message the Lead Engineer"), { target: { value: text } });
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
};

beforeEach(() => {
  ipc.messageLead.mockReturnValue(ok(null));
  ipc.listActiveSessions.mockReturnValue(ok([]));
  ipc.listWorkstreamSessions.mockReturnValue(ok([]));
  ipc.setLeadRemoteControl.mockReturnValue(ok(null));
});
afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.clearAllMocks();
});

const mount = (v: LeadView, onExpand = vi.fn(), onMinimize = vi.fn()) => {
  const ui = (next: LeadView) => (
    <QueryClientProvider client={queryClient}>
      <Board v={next} onExpand={onExpand} onMinimize={onMinimize} />
    </QueryClientProvider>
  );
  const r = render(ui(v));
  return { onExpand, onMinimize, rerender: (next: LeadView) => r.rerender(ui(next)) };
};

describe("the expanded panel", () => {
  it("rests with its top edge above the board, under the header's line", async () => {
    mount(view("lead-session"));
    fireEvent.click(screen.getByRole("button", { name: "Expand the Lead" }));
    const panel = screen.getByRole("button", { name: "Minimize the Lead" }).closest<HTMLElement>(".absolute");
    await waitFor(() => expect(panel?.style.height).toBe("calc(100% + 1px)"));
    expect(panel?.style.transform).toBe("none");
  });
});

describe("sending from the collapsed Lead dock", () => {
  it("expands the dock onto the chat once the send lands", async () => {
    const { onExpand } = mount(view("lead-session"));
    send("check the build");
    await waitFor(() => expect(onExpand).toHaveBeenCalledTimes(1));
    expect(ipc.messageLead).toHaveBeenCalledWith("/repo", "check the build");
    expect(screen.getByText("lead chat")).toBeTruthy();
  });

  it("waits for the Lead's first session, then expands", async () => {
    const { onExpand, rerender } = mount(view(null));
    send("hello");
    await waitFor(() => expect(ipc.messageLead).toHaveBeenCalled());
    await act(async () => {});
    expect(onExpand).not.toHaveBeenCalled();
    rerender(view("lead-session"));
    await waitFor(() => expect(onExpand).toHaveBeenCalledTimes(1));
  });

  it("leaves a dock the user minimized down when the Lead replies", async () => {
    const { onExpand, onMinimize, rerender } = mount(view("lead-session"));
    send("check the build");
    await waitFor(() => expect(onExpand).toHaveBeenCalledTimes(1));
    fireEvent.click(await screen.findByRole("button", { name: "Minimize the Lead" }));
    await waitFor(() => expect(onMinimize).toHaveBeenCalled());
    rerender(view("lead-session", "Build is green"));
    await act(async () => {});
    expect(onExpand).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("button", { name: "Minimize the Lead" })).toBeNull();
  });

  it("stays collapsed when the send fails", async () => {
    ipc.messageLead.mockReturnValue(Promise.resolve({ status: "error", error: { code: "x", message: "no" } }));
    const { onExpand } = mount(view("lead-session"));
    send("check the build");
    await waitFor(() => expect(ipc.messageLead).toHaveBeenCalled());
    await act(async () => {});
    expect(onExpand).not.toHaveBeenCalled();
  });
});
