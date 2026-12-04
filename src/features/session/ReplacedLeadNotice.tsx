import { Button } from "@/components/ui";
import { useProjectLead } from "@/features/lead/lead";
import { useWorkstreamSessions } from "@/lib/queries";
import { openSessionTab } from "./workstreamTabs";

export function ReplacedLeadNotice({
  projectPath,
  workstreamId,
  sessionId,
}: {
  projectPath: string;
  workstreamId: string;
  sessionId: string | null | undefined;
}) {
  const lead = useProjectLead(projectPath)?.view;
  const replaced = Boolean(sessionId && lead?.replaced?.includes(sessionId));
  const current = useWorkstreamSessions(workstreamId, replaced).data?.find((s) => s.id === lead?.sessionId);
  if (!replaced) return null;
  return (
    <div className="flex items-center justify-between gap-3 border-b border-edge bg-panel-2 px-4 py-2">
      <span className="text-meta text-ink-dim">A newer Lead replaced this one. Messages you send here go to it.</span>
      <Button size="sm" disabled={!current} onClick={() => current && openSessionTab(workstreamId, current)}>
        Open current Lead
      </Button>
    </div>
  );
}
