// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ReplacedLeadNotice } from "./ReplacedLeadNotice";

const open = vi.hoisted(() => vi.fn());
vi.mock("./workstreamTabs", () => ({ openSessionTab: open }));
vi.mock("@/features/lead/lead", () => ({
  useProjectLead: () => ({ view: { sessionId: "new", replaced: ["old"] } }),
}));
vi.mock("@/lib/queries", () => ({ useWorkstreamSessions: () => ({ data: [{ id: "new" }] }) }));

afterEach(cleanup);

const show = (sessionId: string) =>
  render(<ReplacedLeadNotice projectPath="/repo" workstreamId="main" sessionId={sessionId} />);

describe("ReplacedLeadNotice", () => {
  it("tells a replaced Lead's tab where its messages go, and opens that Lead", () => {
    show("old");
    expect(screen.getByText(/Messages you send here go to it/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Open current Lead" }));
    expect(open).toHaveBeenCalledWith("main", { id: "new" });
  });

  it("says nothing on the current Lead's tab", () => {
    show("new");
    expect(screen.queryByRole("button")).toBeNull();
  });
});
