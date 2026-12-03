import { getVersion } from "@tauri-apps/api/app";
import { useEffect, useRef } from "react";

import { useBootstrap } from "@/lib/queries";
import { log } from "@/lib/log";
import { owesFirstRun, pathSteps, startsOwedFirstRun } from "./selection";
import { useCommand } from "@/lib/keybindings/registry";
import { resumeTheTour, showWhatsNew, takeTheTour } from "./actions";
import { TourHost } from "./TourHost";
import { ReleaseNotesCard } from "./ReleaseNotesCard";
import { decideReleaseNotes } from "./releaseNotes";
import { WhatsNewCard } from "./WhatsNewCard";
import { oweFirstRun, setAppVersion, startTour, TOUR_STORED_AT_LAUNCH, useTourStore } from "./tourStore";

/** After setup: the release notes card decides once per launch, and first run waits for a project. */
export function useTourLaunch(suspended: boolean): void {
  const bootstrap = useBootstrap().data;
  const version = useTourStore((s) => s.appVersion);
  const decided = useRef(false);

  useEffect(() => {
    void getVersion()
      .then(setAppVersion)
      .catch((e) => log.warn("tour", "reading the app version failed", e));
  }, []);

  useEffect(() => {
    if (suspended || !version || !bootstrap || bootstrap.config.state !== "ready") return;
    const hasProjects = bootstrap.projects.length > 0;
    if (!decided.current) {
      decided.current = true;
      if (owesFirstRun({ stored: TOUR_STORED_AT_LAUNCH, hasProjects })) oweFirstRun(true);
      decideReleaseNotes();
    }
    const { firstRunOwed, firstRun } = useTourStore.getState();
    if (!firstRunOwed || !hasProjects) return;
    oweFirstRun(false);
    if (startsOwedFirstRun({ owed: firstRunOwed, hasProjects, status: firstRun.status })) {
      startTour("firstRun", pathSteps("firstRun"));
    }
  }, [suspended, version, bootstrap]);
}

/** The app shell's one mount point for the guided tour. `suspended` while setup runs. */
export function Tour({ suspended }: { suspended: boolean }) {
  useTourLaunch(suspended);
  useCommand("help.tour", suspended ? null : takeTheTour);
  useCommand("help.whatsNew", suspended ? null : showWhatsNew);
  useCommand("help.resumeTour", suspended ? null : resumeTheTour);
  if (suspended) return null;
  return (
    <>
      <TourHost />
      <WhatsNewCard />
      <ReleaseNotesCard />
    </>
  );
}
