import { useEffect, useRef, useState, type ReactNode } from "react";

import {
  useBackendHealth,
  useBranchPrefixes,
  useProjectDetail,
  useSetBranchPrefixes,
  useSetWorktreeFiles,
  useWorktreeFiles,
} from "@/lib/queries";
import {
  Badge,
  Button,
  Dialog,
  ErrorNote,
  IconButton,
  PageError,
  PageSpinner,
  Spinner,
  TextInput,
} from "@/components/ui";
import { BranchPrefixEditor } from "@/components/BranchPrefixEditor";
import { Icon } from "@/components/Icon";
import type { CheckStatus, HealthCheck } from "@/lib/bindings";
import { isGitProject } from "@/lib/domain/projects";
import { LeadSection } from "./LeadSection";
import { ScriptsCard } from "./ScriptsCard";
import { SectionHeading, SettingsSection } from "./settingsSection";

const CHECK_TONE: Record<CheckStatus, "ok" | "warn" | "bad"> = {
  pass: "ok",
  warn: "warn",
  fail: "bad",
};

function HealthRow({ check }: { check: HealthCheck }) {
  return (
    <div className="flex items-start gap-3 py-1.5">
      <Badge tone={CHECK_TONE[check.status]}>{check.status}</Badge>
      <div className="min-w-0">
        <p className="text-body">{check.label}</p>
        {check.detail && (
          <p className="selectable truncate text-meta text-ink-dim" title={check.detail}>
            {check.detail}
          </p>
        )}
        {check.remedy && check.status !== "pass" && (
          <p className="mt-0.5 text-ui text-warn-ink">{check.remedy}</p>
        )}
      </div>
    </div>
  );
}

function WorktreeFilesCard({ projectPath }: { projectPath: string }) {
  const [newPattern, setNewPattern] = useState("");
  const files = useWorktreeFiles(projectPath);
  const setFiles = useSetWorktreeFiles(projectPath);
  const listRef = useRef<HTMLUListElement>(null);
  const prevLen = useRef(0);

  const list: string[] = files.data ?? [];

  useEffect(() => {
    if (list.length === prevLen.current + 1) {
      listRef.current?.scrollTo({ top: listRef.current.scrollHeight });
    }
    prevLen.current = list.length;
  }, [list.length]);

  function add() {
    const p = newPattern.trim();
    if (!p || list.includes(p)) return;
    setFiles.mutate([...list, p]);
    setNewPattern("");
  }

  function remove(p: string) {
    setFiles.mutate(list.filter((x) => x !== p));
  }

  return (
    <SettingsSection>
      <SectionHeading>Files copied into new worktrees</SectionHeading>
      <p className="mb-3 mt-1.5 max-w-xl text-ui leading-prose text-ink-dim">
        Glob patterns supported.
      </p>
      {files.isLoading && <Spinner />}
      {files.isError && <ErrorNote error={files.error} />}
      {setFiles.isError && <ErrorNote error={setFiles.error} onDismiss={() => setFiles.reset()} />}
      {list.length > 0 && (
        <ul ref={listRef} className="mb-3 max-h-40 space-y-1 overflow-y-auto pr-1">
          {list.map((p) => (
            <li key={p} className="flex items-center gap-2">
              <span className="selectable flex-1 text-meta text-ink">{p}</span>
              <button
                type="button"
                className="shrink-0 rounded px-1 py-0.5 text-ui text-ink-dim hover:bg-edge/60 hover:text-bad"
                onClick={() => remove(p)}
                disabled={setFiles.isPending}
                aria-label={`Remove ${p}`}
              >
                <Icon name="close" size="xs" />
              </button>
            </li>
          ))}
        </ul>
      )}
      <div className="flex gap-2">
        <TextInput
          value={newPattern}
          onChange={(e) => setNewPattern(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") add();
          }}
          placeholder=".env, certs/, config/*.local.json"
          disabled={setFiles.isPending}
        />
        <IconButton
          onClick={add}
          disabled={!newPattern.trim() || setFiles.isPending}
          aria-label="Add file pattern"
          title="Add file pattern"
        >
          <Icon name="add" />
        </IconButton>
      </div>
    </SettingsSection>
  );
}

function BranchPrefixesCard({ projectPath }: { projectPath: string }) {
  const q = useBranchPrefixes(projectPath);
  const save = useSetBranchPrefixes(projectPath);
  return (
    <SettingsSection>
      {q.isLoading && <Spinner />}
      {q.isError && <ErrorNote error={q.error} />}
      {save.isError && <ErrorNote error={save.error} onDismiss={() => save.reset()} />}
      <BranchPrefixEditor
        title={<SectionHeading>Branch types</SectionHeading>}
        description="Customize the branch types for what you're working on in this repo."
        value={q.data?.repo ?? []}
        onChange={(next) => save.mutate(next)}
        disabled={save.isPending}
        blockReseed={save.isPending || save.isError}
        inheritedNote={q.data?.source === "global" ? "Your global types" : "Built-in types"}
      />
    </SettingsSection>
  );
}

type Props = {
  projectPath: string;
  onClose: () => void;
};

type NavItem = { id: string; label: string };

function SectionNav({
  items,
  current,
  onJump,
}: {
  items: NavItem[];
  current: string;
  onJump: (id: string) => void;
}) {
  return (
    <nav aria-label="Sections" className="flex w-44 shrink-0 flex-col gap-0.5 border-r border-edge p-2">
      {items.map((item) => (
        <button
          key={item.id}
          type="button"
          aria-current={item.id === current ? "true" : undefined}
          onClick={() => onJump(item.id)}
          className={
            "rounded-control px-2.5 py-1.5 text-left text-body hover:bg-edge/60 " +
            (item.id === current ? "bg-edge/60 text-ink" : "text-ink-dim")
          }
        >
          {item.label}
        </button>
      ))}
    </nav>
  );
}

function Anchor({ id, children }: { id: string; children: ReactNode }) {
  return (
    <div id={`project-settings-${id}`} data-section={id}>
      {children}
    </div>
  );
}

export function ProjectSettingsDialog({ projectPath, onClose }: Props) {
  const detail = useProjectDetail(projectPath);
  const health = useBackendHealth(projectPath);
  const bodyRef = useRef<HTMLDivElement>(null);
  const [current, setCurrent] = useState("storage");

  const heading = detail.data
    ? `Project settings: ${detail.data.project.mappedName}`
    : "Project settings";
  const gitBacked = isGitProject(detail.data?.project);

  const nav: NavItem[] = [
    { id: "storage", label: "Storage" },
    ...(gitBacked
      ? [
          { id: "lead", label: "Lead Engineer" },
          { id: "files", label: "Worktree files" },
          { id: "branches", label: "Branch types" },
        ]
      : []),
    { id: "scripts", label: "Scripts" },
    { id: "health", label: "Backend health" },
  ];
  const navKey = nav.map((n) => n.id).join();

  // The current section is the last one whose top has scrolled to the body's top edge.
  useEffect(() => {
    const body = bodyRef.current;
    if (!body) return;
    const update = () => {
      const edge = body.getBoundingClientRect().top + 24;
      const sections = Array.from(body.querySelectorAll<HTMLElement>("[data-section]"));
      const atEnd = body.scrollTop + body.clientHeight >= body.scrollHeight - 2;
      const hit = atEnd
        ? sections[sections.length - 1]
        : sections.filter((el) => el.getBoundingClientRect().top <= edge).pop();
      if (hit?.dataset.section) setCurrent(hit.dataset.section);
    };
    update();
    body.addEventListener("scroll", update, { passive: true });
    return () => body.removeEventListener("scroll", update);
  }, [navKey, detail.isLoading]);

  const jump = (id: string) => {
    setCurrent(id);
    document
      .getElementById(`project-settings-${id}`)
      ?.scrollIntoView({ block: "start", behavior: "smooth" });
  };

  return (
    <Dialog
      open
      onClose={onClose}
      seams
      closable
      padded={false}
      scroll={false}
      size="4xl"
      className="h-[85vh]"
      title={
        <>
          {heading}
          {detail.data && (
            <span className="selectable mt-0.5 block text-meta font-normal text-ink-dim">
              {detail.data.project.path}
            </span>
          )}
        </>
      }
    >
      {detail.isLoading ? (
        <PageSpinner />
      ) : detail.isError ? (
        <PageError error={detail.error} />
      ) : (
        <div className="flex min-h-0 flex-1">
          <SectionNav items={nav} current={current} onJump={jump} />
          <div ref={bodyRef} className="min-w-0 flex-1 overflow-y-auto p-4">
            <div className="flex flex-col">
              <Anchor id="storage">
                <SettingsSection first>
                  <SectionHeading>Storage</SectionHeading>
                  <div className="mt-2 text-body">
                    <div className="flex min-w-0 items-center gap-2">
                      <Badge tone={detail.data!.storage ? "accent" : "dim"}>
                        {detail.data!.storage?.backend ?? "local folder"}
                      </Badge>
                      {detail.data!.project.profile && detail.data!.storage && (
                        <span className="shrink-0 text-ink-dim">
                          profile {detail.data!.project.profile}
                        </span>
                      )}
                      {detail.data!.thoughtsRoot && (
                        <span className="selectable min-w-0 truncate text-meta text-ink-dim">
                          {detail.data!.thoughtsRoot}
                        </span>
                      )}
                    </div>
                    {!detail.data!.thoughtsRoot && !gitBacked && (
                      <p className="mt-1 text-ink-dim">
                        Not a git repository, so no branches, worktrees or thoughts. Agents run in
                        the folder itself.
                      </p>
                    )}
                  </div>
                </SettingsSection>
              </Anchor>

              {gitBacked && (
                <Anchor id="lead">
                  <LeadSection projectPath={projectPath} />
                </Anchor>
              )}

              {gitBacked && (
                <Anchor id="files">
                  <WorktreeFilesCard projectPath={projectPath} />
                </Anchor>
              )}

              {gitBacked && (
                <Anchor id="branches">
                  <BranchPrefixesCard projectPath={projectPath} />
                </Anchor>
              )}

              <Anchor id="scripts">
                <ScriptsCard projectPath={projectPath} />
              </Anchor>

              <Anchor id="health">
                <SettingsSection>
                  <div className="flex items-center justify-between gap-3">
                    <SectionHeading>Backend health</SectionHeading>
                    <Button onClick={() => void health.refetch()} busy={health.isFetching}>
                      Run checks
                    </Button>
                  </div>
                  <div className="mt-2 divide-y divide-edge/50 pr-1">
                    {health.isLoading && <Spinner />}
                    {health.data?.checks.map((c) => <HealthRow key={c.id} check={c} />)}
                    {health.isError && <ErrorNote error={health.error} />}
                  </div>
                </SettingsSection>
              </Anchor>
              <div aria-hidden className="h-[40vh] shrink-0" />
            </div>
          </div>
        </div>
      )}
    </Dialog>
  );
}
