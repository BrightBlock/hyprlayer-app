interface Plan {
  phase: string;
  es: number[];
  ok: boolean;
}

interface Vars {
  line: number[];
  st: Record<number, string>;
  gh: Record<number, string>;
  plan: Plan;
  intent: { p: number };
  stopped: boolean;
  owe: string;
  mode: string;
  pc: string;
  bad: string[];
}

export const title = "A merge line, from joining to merged";

const names = (ps: number[]) => ps.map((p) => `#${p}`).join(", ");

export const state = (v: Vars) => {
  if (v.stopped) return "The line is stopped until you or the Lead start it again";
  if (v.intent.p) return `#${v.intent.p} is merging`;
  if (v.plan.phase === "test") return `${names(v.plan.es)} checking together`;
  if (v.plan.phase === "ready")
    return v.mode === "bypass" || v.plan.ok
      ? `${names(v.plan.es)} passed and may merge`
      : `${names(v.plan.es)} passed and need your OK`;
  if (v.owe === "now") return "The target is checked before anything else merges";
  return v.line.length ? `${names(v.line)} in line` : "Nobody is in line";
};

export const group = (v: Vars) =>
  v.bad.length || v.stopped ? "stopped" : v.intent.p || v.plan.phase !== "none" ? "busy" : "settled";

export const colors = { settled: "teal", busy: "orange", stopped: "pink" };

const labels: Record<string, string> = {
  Start: "the server starts the line's runner",
  SecondServer: "a second server starts driving the same line",
  TopGone: "the server sees a pull request was merged or closed at GitHub",
  TopRed: "the server holds a pull request whose GitHub check fails",
  TopStale: "something in the group changed, so it is tested again",
  TopPlan: "the server combines the front of the line",
  TopTarget: "the check runs on the target by itself",
  TestStep: "the check runs on a combination",
  Blame: "the entry that breaks the group goes out",
  TestCancelled: "the check is stopped",
  TopGo: "the server looks at the target and the pull request a last time",
  Save: "the server saves which merge it is about to ask for",
  Ask: "the server asks GitHub to merge",
  Settle: "the server reads whether it merged, and into which tree",
  Leaving: "the runner finds the line empty",
  Exit: "the runner lets go of the line",
  Land: "GitHub merges",
  Refuse: "GitHub refuses the merge",
  Lose: "the merge request never reaches GitHub",
  Crash: "the server dies",
  WatchBack: "a pull request that was fixed or let through goes back in line",
  WatchGone: "the server forgets a pull request that is no longer open",
  PushTarget: "somebody pushes to the target branch",
  TurnsRed: "a GitHub check of a pull request fails",
  Rerun: "somebody runs a failed GitHub check again",
  ChecksEnd: "a GitHub check passes or fails",
  MergeByHand: "somebody merges a pull request by hand",
  Close: "somebody closes a pull request",
  PushHead: "an agent or a stranger pushes to a pull request",
  ReasonGone: "the reason GitHub refused a merge goes away",
  Join: "you put a pull request in line",
  TakeOut: "you take a pull request out",
  Archive: "you archive a workstream or change its pull request",
  Move: "you move a pull request in the line",
  ChangeMode: "you change the Lead's permission mode",
  StartAgain: "you start the line again",
  LeadStarts: "the Lead starts the line again",
  RemoveProject: "you remove the project",
  See: "you read the group that is ready",
  Approve: "you say OK to the group you read",
};

export const step = (action: string) => labels[action] ?? action;
