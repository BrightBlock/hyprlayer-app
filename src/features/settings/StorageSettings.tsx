import { useEffect, useState } from "react";
import { create } from "zustand";

import type { AppSettings, ConnectionStatus } from "@/lib/bindings";
import { onServerReconnected } from "@/lib/events";
import { useConnectionStatus, useSetAppSettings } from "@/lib/queries";
import { restartServer, useServerAutoUpdate } from "@/features/hosts/serverAutoUpdate";
import { Icon } from "@/components/Icon";
import { PathField } from "@/components/PathField";
import { Button, Callout, ErrorNote } from "@/components/ui";
import { SettingsCard } from "@/components/SettingsCard";

import { SettingsPageHeading } from "./SettingsPageHeading";

type PathKey = "worktreeRoot" | "reposRoot";

/** Blank means the server's default. */
function normalize(path: string | null | undefined): string | null {
  return path?.trim() || null;
}

function serverKey(status: ConnectionStatus | undefined): string | null {
  if (!status || status.state !== "connected") return null;
  return status.host?.destination ?? status.localServerName ?? "local";
}

// The worktree location each server was started with, as first read this session.
const useStartedWith = create<Record<string, string | null>>(() => ({}));

onServerReconnected(() => useStartedWith.setState({}, true));

function useWorktreeRootStartedWith(saved: string | null): string | null | undefined {
  const key = serverKey(useConnectionStatus().data);
  const startedWith = useStartedWith((s) => (key === null ? undefined : s[key]));
  const recorded = useStartedWith((s) => key !== null && key in s);
  useEffect(() => {
    if (key !== null && !recorded) useStartedWith.setState({ [key]: saved });
  }, [key, recorded, saved]);
  return recorded ? startedWith : undefined;
}

export function StorageSettings({
  settings,
  defaultReposRoot,
}: {
  settings: AppSettings;
  defaultReposRoot: string;
}) {
  const save = useSetAppSettings();
  const savedWorktreeRoot = normalize(settings.worktreeRoot);
  const startedWith = useWorktreeRootStartedWith(savedWorktreeRoot);
  const needsRestart = startedWith !== undefined && startedWith !== savedWorktreeRoot;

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

  return (
    <div className="py-3.5">
      <p className="text-body text-ink">{title}</p>
      <p className="mt-0.5 text-ui text-ink-dim">{help}</p>
      <div className="mt-2.5">
        <PathField
          value={draft}
          onChange={setDraft}
          onCommit={onCommit}
          placeholder={placeholder}
          browseTitle={title}
          aria-label={title}
        />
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
