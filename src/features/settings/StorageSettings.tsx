import { useState } from "react";

import type { AppSettings } from "@/lib/bindings";
import { useRunningWorktreeRoot, useSetAppSettings } from "@/lib/queries";
import { restartServer, useServerAutoUpdate } from "@/features/hosts/serverAutoUpdate";
import { Icon } from "@/components/Icon";
import { PathField } from "@/components/PathField";
import { Button, Callout, ErrorNote } from "@/components/ui";
import { SettingsCard } from "@/components/SettingsCard";

import { SettingsPageHeading } from "./SettingsPageHeading";
import { isFullPath, namesRoot } from "./storagePath";

type PathKey = "worktreeRoot" | "reposRoot";

/** Blank means the server's default. */
function normalize(path: string | null | undefined): string | null {
  return path?.trim() || null;
}

const NOT_FULL_PATH = "Use a full path, like /home/you/worktrees or ~/worktrees.";

/** The saved worktree location differs from the one the running server opened with. */
function useRestartNeeded(saved: string | null): boolean {
  const running = useRunningWorktreeRoot().data;
  if (!running) return false;
  if (saved !== null) return !namesRoot(saved, running.root);
  // Blank is the default, so only a root the setting named at the time differs.
  return running.setting != null && namesRoot(running.setting, running.root);
}

export function StorageSettings({
  settings,
  defaultReposRoot,
}: {
  settings: AppSettings;
  defaultReposRoot: string;
}) {
  const save = useSetAppSettings();
  const needsRestart = useRestartNeeded(normalize(settings.worktreeRoot));

  function commit(key: PathKey, value: string) {
    const next = normalize(value);
    if (next === normalize(settings[key])) return;
    save.mutate({ ...settings, [key]: next });
  }

  return (
    <>
      <SettingsPageHeading
        title="Storage"
        description="Where worktrees and cloned projects live on this server."
      />

      {save.isError && <ErrorNote error={save.error} onDismiss={() => save.reset()} />}

      <SettingsCard>
        <div className="divide-y divide-edge/50">
          <PathRow
            key={`worktree:${settings.worktreeRoot ?? ""}`}
            title="Worktree location"
            help="Applies after the server restarts."
            saved={settings.worktreeRoot}
            placeholder="Default"
            onCommit={(value) => commit("worktreeRoot", value)}
          />
          <PathRow
            key={`repos:${settings.reposRoot ?? ""}`}
            title="Cloned projects location"
            help="For projects cloned from Add project."
            saved={settings.reposRoot}
            // With no setting, the server reports its default here.
            placeholder={normalize(settings.reposRoot) ? "Default" : defaultReposRoot}
            onCommit={(value) => commit("reposRoot", value)}
          />
        </div>
      </SettingsCard>

      {needsRestart && <RestartBanner />}
    </>
  );
}

function PathRow({
  title,
  help,
  saved,
  placeholder,
  onCommit,
}: {
  title: string;
  help: string;
  saved: string | null | undefined;
  placeholder: string;
  onCommit: (value: string) => void;
}) {
  const [draft, setDraft] = useState(saved ?? "");
  const [invalid, setInvalid] = useState(false);

  function edit(value: string) {
    setDraft(value);
    setInvalid(false);
  }

  function commit(value: string) {
    const full = isFullPath(value);
    setInvalid(!full);
    if (full) onCommit(value);
  }

  return (
    <div className="py-3.5">
      <p className="text-body text-ink">{title}</p>
      <p className="mt-0.5 text-ui text-ink-dim">{help}</p>
      <div className="mt-2.5">
        <PathField
          value={draft}
          onChange={edit}
          onCommit={commit}
          placeholder={placeholder}
          browseTitle={title}
          aria-label={title}
        />
        {invalid && <p className="mt-1.5 text-ui text-bad">{NOT_FULL_PATH}</p>}
      </div>
    </div>
  );
}

function RestartBanner() {
  const restarting = useServerAutoUpdate((s) => s.updating);
  const [error, setError] = useState<unknown>(null);

  function restart() {
    setError(null);
    restartServer().catch(setError);
  }

  return (
    <div className="space-y-2">
      <Callout tone="warn" icon={<Icon name="warning" size="sm" />}>
        <span className="flex items-center justify-between gap-3">
          <span>
            The server uses the new location once it restarts. Restarting ends running chats and
            terminals; idle CLI agents come back.
          </span>
          <Button className="shrink-0" onClick={restart} busy={restarting} disabled={restarting}>
            Restart server
          </Button>
        </span>
      </Callout>
      {error != null && <ErrorNote error={error} onDismiss={() => setError(null)} />}
    </div>
  );
}
