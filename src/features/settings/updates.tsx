import { useEffect, useState } from "react";

import { CAN_SELF_INSTALL, useUpdate } from "@/lib/updater";
import { SETTINGS_CARD_DESCRIPTION, SettingsCardTitle } from "@/components/SettingsCard";
import { Button, Card, cx, DropdownSelect, ErrorNote, SettingRow } from "@/components/ui";
import { formatRelativeTime } from "@/lib/format";
import { bundledReleaseNotes } from "@/lib/releaseNotes";
import { compareVersions } from "@/lib/version";
import { markReleaseNotesSeen, releaseNotesInSettings, useReleaseNotesStore } from "@/lib/releaseNotesSeen";
import type { PackageCommands, ReleaseChannel, ReleaseNotes } from "@/lib/bindings";

/** The lines to show when no manifest named the packages. From 0.10.0 their names change. */
function fallbackCommands(version: string): string[][] {
  const [deb, rpm] =
    compareVersions(version, "0.10.0") < 0
      ? ["Hyprlayer_<version>_amd64.deb", "Hyprlayer-<version>-1.x86_64.rpm"]
      : [`hyprlayer-desktop_${version}_amd64.deb`, `hyprlayer-desktop-${version}.x86_64.rpm`];
  return [
    ["Arch (AUR)", "paru -Syu hyprlayer-desktop-bin"],
    ["Debian / Ubuntu", `sudo apt install ./${deb}`],
    ["Fedora / RHEL", `sudo dnf upgrade ./${rpm}`],
  ];
}

const CHANNELS: { value: ReleaseChannel; label: string }[] = [
  { value: "stable", label: "Stable" },
  { value: "rc", label: "Dev" },
];

function manifestCommands({ aur, deb, rpm }: PackageCommands, channel: ReleaseChannel): string[][] {
  return [
    [channel === "rc" ? "Arch (AUR), answer y to replace the Stable package" : "Arch (AUR)", aur],
    ...(deb ? [["Debian / Ubuntu", deb]] : []),
    ...(rpm ? [["Fedora / RHEL", rpm]] : []),
  ];
}

export function UpdatesCard() {
  const appVersion = useUpdate((s) => s.currentVersion);
  const pendingVersion = useUpdate((s) => s.pendingVersion);
  const changelog = useUpdate((s) => s.changelog);
  const installing = useUpdate((s) => s.installing);
  const lastChecked = useUpdate((s) => s.lastChecked);
  const checkNow = useUpdate((s) => s.checkNow);
  const install = useUpdate((s) => s.install);
  const packages = useUpdate((s) => s.packages);
  const channel = useUpdate((s) => s.channel);
  const setChannel = useUpdate((s) => s.setChannel);
  const [channelError, setChannelError] = useState<unknown>(null);

  const [notesOpen, setNotesOpen] = useState(false);
  const [checking, setChecking] = useState(false);
  const [result, setResult] = useState<"available" | "uptodate" | "error" | null>(null);

  const entry = changelog?.find((e) => e.version === pendingVersion) ?? null;
  const current = bundledReleaseNotes();
  const busy = installing !== null;
  // Snapshot at mount so marking it seen below doesn't hide it mid-visit.
  const [inSettings] = useState(() => current !== null && releaseNotesInSettings(current.version));
  // The What's new card says the same thing: not both at once, nor after it was closed.
  const cardSaysIt = useReleaseNotesStore((s) => s.open !== null || s.dismissed === current?.version);
  const showCurrent = !pendingVersion && current !== null && inSettings && !cardSaysIt;
  const currentVersion = showCurrent ? current.version : null;

  useEffect(() => {
    if (currentVersion) markReleaseNotesSeen(currentVersion);
  }, [currentVersion]);

  const onCheck = async () => {
    setChecking(true);
    setResult(null);
    setResult(await checkNow());
    setChecking(false);
  };

  const onChannel = async (next: ReleaseChannel) => {
    setChannelError(null);
    try {
      await setChannel(next);
    } catch (e) {
      setChannelError(e);
      return;
    }
    await onCheck();
  };

  return (
    <Card className="p-0">
      <div className="p-4 pb-3">
        <SettingsCardTitle className="mb-0">Hyprlayer {appVersion || "—"}</SettingsCardTitle>
        {current !== null && !showCurrent && (
          <button
            type="button"
            aria-expanded={notesOpen}
            onClick={() => setNotesOpen((open) => !open)}
            className={cx("mt-1 underline hover:text-ink", SETTINGS_CARD_DESCRIPTION)}
          >
            What’s new in this version
          </button>
        )}
      </div>

      <div className="mx-4 border-t border-edge-2">
        <SettingRow
          title="Updates"
          control={
            <Button onClick={() => void onCheck()} busy={checking}>
              Check now
            </Button>
          }
        >
          {pendingVersion ? (
            <span className="text-warn-ink">{pendingVersion} available</span>
          ) : result === "error" ? (
            <span className="text-warn-ink">Couldn’t check</span>
          ) : lastChecked === null ? (
            "Not checked yet"
          ) : (
            "Up to date"
          )}
          {lastChecked !== null && <>. Checked {formatRelativeTime(lastChecked)}.</>}
        </SettingRow>
      </div>

      <div className="mx-4 border-t border-edge-2">
        {channelError !== null && (
          <div className="pt-3">
            <ErrorNote error={channelError} onDismiss={() => setChannelError(null)} />
          </div>
        )}
        <SettingRow
          title="Release channel"
          control={
            <DropdownSelect
              aria-label="Release channel"
              className="min-w-32"
              value={channel}
              options={CHANNELS}
              disabled={busy}
              onChange={(v) => {
                const next = CHANNELS.find((c) => c.value === v);
                if (next && next.value !== channel) void onChannel(next.value);
              }}
            />
          }
        >
          Dev gets builds before they&apos;re stable.
        </SettingRow>
      </div>

      {pendingVersion && (
        <div className="mx-4 mb-4 rounded-md border border-accent/40 bg-accent/10 p-3">
          <div className="flex items-center justify-between gap-2">
            <span className="text-body font-medium text-ink">
              Version <span className="font-mono">{pendingVersion}</span> is available
            </span>
            {CAN_SELF_INSTALL && (
              <Button variant="primary" onClick={() => void install()} busy={busy}>
                {installing === "installing" ? "Restarting…" : "Update & restart"}
              </Button>
            )}
          </div>
          {entry && <NotesList entry={entry} />}
          {!CAN_SELF_INSTALL && (
            <div className="mt-3 border-t border-edge/60 pt-2">
              <p className="text-body text-ink-dim">
                {channel === "rc" && packages ? "Install the Dev build with your package manager:" : "Install it with your package manager:"}
              </p>
              <dl className="mt-1.5 space-y-1">
                {(packages ? manifestCommands(packages, channel) : fallbackCommands(pendingVersion)).map(([distro, command]) => (
                  <div key={distro} className="flex flex-wrap items-baseline gap-x-2">
                    <dt className="text-ui text-ink-dim">{distro}</dt>
                    <dd className="min-w-0 select-text break-all text-meta text-ink">{command}</dd>
                  </div>
                ))}
              </dl>
            </div>
          )}
        </div>
      )}

      {current !== null && (showCurrent || notesOpen) && (
        <div className="mx-4 mb-4 border-t border-edge-2 pt-3">
          <span className="text-body font-medium text-ink">What’s new in v{current.version}</span>
          <NotesList entry={current} />
        </div>
      )}
    </Card>
  );
}

function NotesList({ entry }: { entry: ReleaseNotes }) {
  return (
    <>
      {entry.summary && <p className="mt-2 text-body text-ink-dim">{entry.summary}</p>}
      {entry.notes.length > 0 && (
        <ul className="mt-2 list-disc space-y-0.5 pl-5 text-body text-ink-dim">
          {entry.notes.map((note, i) => (
            <li key={i}>{note}</li>
          ))}
        </ul>
      )}
    </>
  );
}
