# ADR 0015: A pull request can merge after one in another project

**Status:** proposed · 2026-12-29 · nothing built

The ticket is #725. It builds on the merge queue (#723) and on the hold for failing GitHub checks (#706). Everything said here
about today's code was read at commit `b558f1651`. Read the named code again before you build: it moves.

This page describes what to build and why. It binds nobody until the owner has answered the four questions at the end and the
status says accepted.

## Decision

Each project keeps its own merge queue. A **link** joins two pull requests in different projects and says one thing: this one
merges after that one. The later pull request keeps its place in its own queue, and others pass it, until the earlier one has
merged. The earlier one never waits (proposed, question 1). Nothing is ever undone.

The example on this page is a back end project `api` with pull request #88 ("Order totals") and a front end project
`storefront` with #420 ("Guest checkout"), which needs #88. The larger example adds `payments` and `mobile`: storefront #420 goes after api #88
and payments #61, storefront #418 after payments #64, and mobile #37 after api #88.

| Word | Means |
|---|---|
| link | one pair: a later pull request and an earlier one |
| later | the one that waits (storefront #420) |
| earlier | the one it waits for (api #88) |
| open link | the earlier one hasn't merged into its target yet |
| half way | an earlier one has merged and the later one is stopped or out of its queue |

### What a link is

- One link is one pair. A pull request can go after several others, and several can go after the same one. All the earlier ones must merge
  before the later one may. Making or removing one link leaves the rest alone.
- Any shape across any number of projects is allowed, except a circle.
- A link names the earlier pull request by repository and number, not by workstream. It holds across pushes and after an archive.
- "Merged" means GitHub reports it merged into the target stored in the link. It makes no difference whether the queue or a person merged it. A close, or a merge into
  another branch, doesn't count.
- That target is the branch the earlier one ends on: its queue's target if it is in a queue, else its base branch. If the base is the
  branch of another open pull request, follow the stack down (`pr::open_pr_of`) to a branch that isn't. GitHub retargets a stacked pull request when the one below it
  merges, so its base at the time of linking would never match.
- A link lasts while the later pull request is open and its workstream exists, in the queue or not. One that is taken out and
  put back waits again.
- Two pull requests of the same project are not linked. Their own queue already has an order.
- Merged is not deployed. If the front end's check calls a running back end, the order helps only once that back end is deployed.

**Why not one shared group.** GitHub merges in one repository at a time, so a shared group also merges one first and can also stop half way.

| | A link (order) | One shared group |
|---|---|---|
| Merges at GitHub | one after the other | one after the other |
| New state | one row for each pair | a group owned by two queues |
| Runners and locks | unchanged | one runner for two projects, or two locks held at once |
| One side is slow or fails | the other queue goes on | both queues wait |
| Back end first, then front end | yes | yes |
| Two that can't live apart | no | not truly, GitHub still merges one first |

The group costs more and doesn't give the one thing it promises. A link can't prevent a half-way stop either. It keeps the order
right, makes such a stop less likely, and shows it plainly on both boards.

### What the user sees

The pictures are **mock-ups, not a build**. They are captures of the running app with the changed parts drawn over them in the app's own fonts and colours,
and every name in them is invented.

These rules are settled for the merge queue and hold here too. The teal bar and number on the left give the order, with no text beside
them, and numbers count within a project's own queue. A card has one short line, and details are one step away. No explaining text sits under titles.
The app says "merge queue" or "queue", never "line". No native alerts.

![Four linked projects, with the card of the api tile open](0015/waiting.png)

**A board card has a left text and a right text** (proposed, question 2). These are all the states of the later pull request. `›` means the text opens the panel.

| State | Left | Right | Bar and number |
|---|---|---|---|
| Waits for one, which is moving | `After api #88 ›` dim | `#420` | yes, pale |
| Waits for several | `After api #88 + 1 ›` dim | `#420` | yes, pale |
| Waits for one that isn't moving | `After api #88 ›` amber | `#420` | none |
| One of two has merged | `After payments #61 ›` | `#420` | yes, pale |
| Checked early together (phase 2) | `Checking with api #88` blue | `#420` | yes |
| All merged, waits for its turn | empty, as today | `api #88 merged` dim | yes, pale |
| All merged, being checked | `Checking 2m` blue | `api #88 merged` dim | yes |
| All merged, needs the OK | `Needs your OK` amber | `Merge` button | yes |
| Half way, check failed | `Check failed ›` red | `api merged` amber | none |
| Half way, conflict | `Conflict: 1 file ›` red | `api merged` amber | none |
| Half way, a GitHub check fails | `Checks failing: lint` amber | `api merged` amber | none |
| Two merged, later one stopped | its own reason | `api + 1 merged` amber | none |

"Isn't moving" means the earlier one is closed, not in a queue, failed, blocked, merged into another branch or can't be read, or its queue is stopped or held.

The earlier pull request's card in its own project:

| State | Left | Right |
|---|---|---|
| One waits for it | `Checking 6m` (its own state) | `storefront waits` dim |
| Several wait for it | its own state | `2 waiting` dim |
| Merged, and the later one isn't moving | `storefront not merged ›` amber | `#88` |
| Merged, and the later one is moving, merged or closed | `Merged 12m ago` green | `#88` |

If several later ones are stopped, the first card text names one and adds the rest: `storefront + 1 not merged ›`.
A long project name is cut. The pull request number and the word "merged" never are.

![Every card state, dark and light](0015/every-card.png)

The later one goes ahead once the earlier one has merged:

![The later one is being checked after api #88 merged](0015/second-going.png)

**The sidebar row** says the same in its second line, after the chip:

| State | Row |
|---|---|
| Waits | `MERGE 3` `after api #88`, or `after api + 1` |
| Checked early together (phase 2) | `CHECKING 1` `with api #88` |
| All merged, moving | `CHECKING 1` `api #88 merged` |
| Half way | `WORKING` `api #88 merged` amber, or `api + 1 merged` amber |
| Earlier one, merged, the later one stopped | `storefront #420 not merged` amber |

**The panel** opens from the card's left text. It is the failure panel that exists today, with a row for each pull request.

- Waiting: title `Guest checkout`, text `Merges after api #88`, button `Unlink from api #88`, close. Below, a row for each earlier one and one for this
  one: project tile, title, project and number, state. With several links, each earlier row has its own Unlink button and the header has none.
- Half way: title `Guest checkout`, text `Check failed 1m ago`, copy, close. The rows, then the check's output.
- From the earlier one: title `Order totals`, text `2 pull requests wait for this one`, close. Each waiting pull request, and under it an `after …` row for each one it goes after.
- When the two targets differ, the row names the target.

![The panel while waiting](0015/panel-waiting.png)

![The panel when it has stopped half way](0015/panel-half-way.png)

![The api board, with the panel of the pull request two others wait for](0015/other-board.png)

**The project tile** gets a small link mark at its top right corner (proposed, question 3).

- Teal: the project has an open link or one that is going on. Amber: one of its links is half way and the later one is stopped. No mark: no link.
- A link that waits for something that isn't moving is amber on the card and teal on the tile. Nothing has merged yet, so nothing is left behind.
- Resting on the tile, or reaching it with the keyboard, opens a card titled `Linked with api`. It lists each waiting pull request and under it the ones it goes after, with their states.
  The list takes the place of the name tip. There is no second popup.
- That corner is free today. The amber count of workstreams that need you is at the bottom right and the owner's initials are at the bottom left. The count goes on meaning only "needs you", so both can show.

![Half way: amber marks, and the card that says why](0015/half-way.png)

**Making a link.** The card's menu has `Merge after ›` today. The submenu gets a section for each project with pull requests in a queue, under the project's name.

- In the card's own project the choice stays what it is: a position. One tick, and a new pick replaces it (`MergePlace::After`).
- In other projects a pick adds a link and a second pick on the same row removes it. Several can be ticked.
- An entry that would make a circle is disabled and says why.
- `Find a pull request…` opens a dialog titled `Merge Guest checkout after`, with a search over the open pull requests of the projects on this server and a button `Merge after api #88`.
- On a card that isn't in the queue, a pick in another project puts it at the back of its queue and links it, in one save. If it can't join, no link is made.

![The menu, grouped by project](0015/making-a-link.png)

### When it stops half way

api #88 has merged. Its queue goes on. storefront #420 is treated like any other pull request.

| What happens to #420 | What the queue does |
|---|---|
| Its check fails | takes it out and tells its agent, and it comes back once it is fixed |
| It conflicts | the same, and a conflict from a squashed stack keeps its place, as today |
| A GitHub check fails | it keeps its place and others pass (#706) |
| A new push | checks it again with the new code, and the link stays |
| It needs the OK | waits for the OK |
| It is taken out | nothing more, and it stays half way |
| It is closed | the link goes, and so does the mark |

The app never reverts by itself and doesn't offer to. The ways out are a person's or an agent's: fix #420, or open a pull request in api that reverts #88.
A half-way pull request counts as needing you only when no agent is working on it.

### Limits

| Case | What happens |
|---|---|
| Projects on different servers | Not offered. The menu lists only this server's projects. The link stores a GitHub address, so it can come later. |
| api is removed from the app | The link stays and #420 still waits. The server reads #88 through storefront. Unlink to go on. |
| storefront is removed | Its links go with it. |
| #88's workstream is archived, or #88 is taken out of its queue | #420 keeps waiting for the pull request, amber. |
| #420's workstream is archived, or its pull request is detached or changed | It leaves the queue as today, and its links go. |
| #88 is closed | #420 waits, amber, until you unlink it. It never merges by itself. |
| #88 is reopened | It counts as moving again once it is in its queue. |
| #88 merges into another branch | #420 waits, amber. Unlink, or link again. |
| The account can't read #88 | #420 waits, amber. The rest of its queue goes on. |
| A circle | Refused when the link is made. |
| A circle made later by a stack change at GitHub | Both wait, amber, until you unlink one. |
| api's queue is stopped or held | #420 waits, amber. The rest of storefront's queue goes on. |
| storefront's queue is stopped | #88 still merges. That can leave it half way, and both boards say so. |
| Different targets | Allowed. |
| Pull requests stacked on #420 | They wait too, by today's rule for stacks. |

### Who may make and remove a link

| | Make | Remove |
|---|---|---|
| The user | any | any |
| A project's sitting Lead (phase 3, proposed, question 4) | one that makes its own project's pull request wait | one that a Lead of the same project made |
| Other agents | no | no |

- Removing a link can let something merge, so a Lead can't remove one the user made.
- **Each pull request needs only its own project's OK.** A link gives no OK and takes none away. If api runs in bypass and storefront doesn't, #88 merges by itself and #420 waits for your OK.
- Until phase 3, `agent_access.rs` excludes all the link commands for every agent, the two that read included: they show other projects' work.
- The app doesn't message the later one's agent about a wait, as there is nothing for it to do. It is told when its check fails, as today.

## How it works

From here on, `core/`, `server/`, `models/`, `proto/`, `desktop/`, `verify/` and `e2e/` stand for `crates/hyprlayer-…/`, so `core/src` is `crates/hyprlayer-core/src`.

### Today's code, and what follows from it

| Fact | Where | What follows |
|---|---|---|
| A held stack leaves the queue: `hold_above` moves it to `Line.out`, and `bring_back` puts it back **at the end** | `core/src/merge_line/{mod,run}.rs` | `Status::Held` is the wrong model for a link. |
| An entry with a failing GitHub check **keeps its place**: `Status::Blocked` stays in `Line.entries` | `hold_for_checks`, `hold_in_place` | This is the pattern to copy. |
| `MergeEntryState::WaitsForBase` is only how `Status::Held` is sent to the app | `state` in `view.rs` | A link doesn't reuse it. A linked entry is sent as `waiting` with its place. |
| `candidates` takes only `Status::Waiting` and passes over the rest | `run.rs` | A new status is passed over with no change there. `begin` checks again through `still_picks`. |
| A runner with entries looks again after 60 s | `LOOK` in `runner.rs` | A lost wake-up is a delay, not a wait for ever. |
| A stopped queue still looks at GitHub, it only starts nothing | `turn` in `runner.rs` | A stopped later queue still learns that the earlier one merged. |
| A read error in `look` holds the whole queue | `facts`, `hold` | Reading a linked pull request must not go that way. |
| `watched` returns numbers of the queue's own repository | `run.rs` | Links need repository and number, so read them apart. |
| Merged entries are forgotten after a day | `forget_old` | The link must store the merge itself. |
| The number on the card is counted by the app, not the server | `queue_number`, `entry_takes_bar` | The app must know that a link isn't moving. |

### Stored data

A new table `merge_links`, added as a new step at the end of `MIGRATIONS`, with one row for each pair.

| Field | Notes |
|---|---|
| `id` | |
| `project_path`, `workstream_id`, `pr` | The later one. `project_path` references `projects(path)` with `ON DELETE CASCADE`. |
| `earlier_host`, `earlier_owner`, `earlier_name`, `earlier_pr`, `earlier_target` | The earlier one, as GitHub knows it. |
| `earlier_project_path`, `earlier_workstream_id` | Optional and for display and wake-ups only. **No cascade**: if the row went with the project, the later one would merge without waiting. |
| `earlier_title`, `earlier_state` | What the last read found, for display. |
| `made_by`, `made_at` | The user or a Lead. |
| `merged_at`, `merged_commit` | Empty until it has merged into `earlier_target`. |

It is unique over the later project and number and the earlier repository and number, so making a link twice is harmless.
A row is deleted when the later pull request merges or closes, when it is detached or changed, when its workstream is archived, and when its project is removed.

`Status` gets a variant `Linked { since }`. It replaces `Waiting` in `Line.entries` while the entry has an open link.

### The one place that decides

A pure function `apply_links(lines, links)` in `core/src/merge_line` runs at the end of every `edit_merge_lines`, in the same transaction, which also reads the project's rows:

- a `Waiting` entry with an open link becomes `Linked`,
- a `Linked` entry with no open link becomes `Waiting` in the same place,
- if a link was added to an entry of the group under test, that group ends. If the entry is merging, the link is refused.

The reasons that send an entry out today (needs review, draft, behind) still send a linked one out, and it comes back at the end. Only the wait for the link keeps the place.

Failed, conflicting and blocked entries keep their status. They become `Waiting` when they come back, and `Linked` in the same save if a link is open.
So every save that could start a merge has read the links in its own transaction, and `candidates`, `begin` and `ask` need no change.

Look at every use of `Status::Waiting` when you add the variant. `view::waiting` must count `Linked` entries in `place`, and `should_wake_for` must treat `Linked` like `Waiting`.
`look` in `runner.rs` clones the line inside its edit, so before `apply_links` has run. Give it the line as saved. If you don't, a round can combine a linked entry for nothing, though `begin` still refuses it.
The compiler finds the `match`es. It doesn't find the comparisons with `==`.

### Noting a merge

One function sets `merged_at` and `merged_commit`, only if they are empty and the merge went into `earlier_target`. Doing it twice is harmless. Three places call it:

1. The save in which the earlier queue records its own merge. It writes the link rows only, never the other project's queue.
2. `PrStatusChanged` with a merged state for a workstream that is some link's earlier one, after one read of its facts. This covers a merge by hand.
3. The later runner's `look`, for each open link, through `facts` with the earlier repository. This covers an earlier one without a workstream or project.

The third costs one GitHub read for each open link at each look. If it fails, the entry stays `Linked`, its state reads as not moving, and the queue goes on. It never holds the queue.

### Runners, locks and wake-ups

`MergeRunners` keeps one runner and one lock file for each project and target. **No new lock is needed.** Neither runner waits for the other, and link rows change only in short transactions of the one database.

| When | Wake |
|---|---|
| The earlier entry merges | each later queue |
| The earlier entry leaves its queue, or its queue stops | none, only the event below, because the later one still waits |
| `PrStatusChanged` says an earlier one is no longer open | each later queue |
| A link is made or removed | the later queue |
| The server starts | every queue with work, through `kick_all`, as today |
| Nothing arrives | the later runner looks after 60 s |

Don't wake the later queue on every change of the earlier one: each look reads GitHub. Send `MergeLineChanged` for the projects on both sides whenever a link or the state it shows changes.
It exists and the app already reads the queue again on it, so no new event is needed.

### Circles

A link is checked against all links on the server plus the stacks in all queues, in the transaction that saves it. A stacked pull request goes after the one it sits on, so that counts as a step.
`join` makes the same check, because joining can put a linked pull request on a stack. A circle gives the new refusal `link_circle`.

### Commands and types

| Command | Does |
|---|---|
| `list_merge_links() -> Vec<MergeLink>` | All links on the server. Cards, the other board, tiles and menus all read this one list. |
| `add_merge_link(workstream_id, earlier) -> MergeLink` | Links, and first joins the queue at the back if needed, in one save. `earlier` is a repository and a number. |
| `remove_merge_link(id) -> ()` | Unlinks. Removing one that is gone succeeds. |
| `find_merge_link_targets(workstream_id, query)` | The open pull requests `Find a pull request…` offers. |

In `models/src/merge_line.rs`:

- `MergeLink { id, later, earlier, phase, made_by, merged_at }`.
- `MergeLinkEnd { repository, pr_number, project_path?, workstream_id?, title, target, pr_state, queue_state? }`, where `queue_state` is a `MergeEntryState`.
- `MergeLinkPhase`, worked out by the server so that the app only draws it. An unknown value reads as `stalled`.

| Phase | Means | Card | Tile |
|---|---|---|---|
| `waits` | the earlier one is moving | dim | teal |
| `stalled` | the earlier one isn't moving | amber, no number | teal |
| `going` | the earlier one merged, the later one is moving | dim | teal |
| `half_way` | the earlier one merged, the later one is stopped or out | amber | amber |

With several links, each has its own phase, and these rules put them together:

- A merged link whose later one still waits for another link is `going`, also when that other link is `stalled`. It turns `half_way` when the later one fails, conflicts, is blocked or is out.
- The card is amber without a number if any of its open links is `stalled`. It names a stalled link first, then the one made first, and counts only open links in `+ 1`.
- A tile is amber if any link of the project is `half_way`, else teal.

`MergeRefusal` gets `link_circle` and `link_same_project`. The new vocabulary types go into the table in `.claude/rules/ia-vocabulary.md`.

### Old and new versions side by side

| | What happens |
|---|---|
| Older app, newer server | The server still sends `waiting` with a place for a linked entry. The app shows the number and an empty line. The order holds. |
| Newer app, older server | The app sees no `merge_links` feature in the hello and offers no links. |
| Server downgraded while an entry is `Linked` | The older server can't read that queue row. It merges nothing in **any** queue of that project until it is updated again. That is the safe side, and it is why the wait is a stored status and not only a row in the new table. |
| The same, for other projects | Today `kick_all` reads all projects into one result, so one unreadable row also stops the start-up wake of **every** project's queues until some other event wakes them. Fix `kick_all` to skip a project it can't read. An older server that is already released keeps the fault. |
| Server downgraded while the linked one is out, failed or blocked | The older server knows no link. If the entry comes back there, it merges without waiting. Nothing prevents this. Say so in the release notes. |

Add the feature `merge_links` to `proto/src/lib.rs` beside `MERGE_LINE`, and mark the app's calls `// server-compat: gated on merge_links`. Bump the server version. `MIN_SERVER_VERSION` and `PROTOCOL_VERSION` stay.

## The model's rules

The merge line model is `verify/src/models/merge_line.rs`, and `.claude/skills/verify-merge-line/SKILL.md` lists its 19 rules. Its closest ones are `HeldInPlace`, `HeldGoesOn` and `NeverStuck`.
An earlier pull request is an outside fact that changes (`open`, `merged`, `merged elsewhere`, `closed`), not a second queue. That keeps the model small.

| Rule | In one sentence | Planted bugs that must break it |
|---|---|---|
| `LinkedFirst` | A linked pull request is asked for only after every one it goes after has merged into its target. | One merged link is taken for all. A close or a merge into another branch counts. A link added to a tested group doesn't end the group. |
| `LinkedInPlace` | A wait for another project never moves a pull request or takes it out. | A linked entry is sent out like a held stack. |
| `LinkedGoesOn` | Once all the earlier ones have merged, the later one stops waiting for them. | It never lets go. It reads only the earlier queue, which doesn't know of a merge by hand. |
| `NeverStuck` (exists) | Again and again the line reaches a point where nothing is left for the server to do. | Nobody may pass a linked entry. |
| `TestedWithLinked` (phase 2) | An early check counts only if each earlier one merged with exactly the code it ran with. | The early result is kept after the earlier one changed. |

`LinkedGoesOn` and `NeverStuck` are liveness rules. An entry with an open link counts as waiting for somebody else, as a failing check does. A lost wake-up breaks neither, because the runner looks again.

| Config | What happens in it |
|---|---|
| `current-link` | two entries, one goes after two outside pull requests |
| `current-link_people` | links made and removed, an entry taken out or moved |
| `current-link_stack` | three stacked, the lowest one linked |
| `current-link_red` | a linked one whose GitHub check fails |
| `current-link_crash` | a crash between the earlier merge and the note of it |
| `current-live_link` | small, for the liveness rules |

Circles are refused where a link is made. That is a check on rows and not part of this model.

## Phases

| Phase | Delivers | Proof |
|---|---|---|
| 1. Order by hand | Links with one or several, the wait, the half-way state on both boards, unlink, the tile mark | The model's three new rules, two server scenarios, one app scenario, a live check |
| 2. Testing together | `HL_LINKED_DIR` and the early check | `TestedWithLinked`, one server scenario |
| 3. Leads | A Lead links its own project's work, also from a finished handover | One server scenario in `leads_across_projects` or `merge_line` |

Phase 1 is useful alone. It replaces watching one queue to start the other, and the front end's check runs once the back end is on its target. Use it for a while before you decide on phase 2.

### Phase 1, in build order

Each step ends in a check. Steps 1 to 4 change nothing a user can see.

| # | Build | Files | Check |
|---|---|---|---|
| 1 | The model: outside pull requests, `Linked`, the three rules, the configs and planted bugs. Write it first. | `verify/src/models/merge_line.rs`, `.claude/skills/verify-merge-line/{SKILL.md,expected.txt}` | `check.sh`: every `current-*` passes as expected and every planted bug fails its rule |
| 2 | Types and storage: `MergeLink`, `MergeLinkEnd`, `MergeLinkPhase`, the refusals, the migration, reading and writing link rows, `kick_all` skips an unreadable project | `models/src/merge_line.rs`, `core/src/store/{migrations,merge_lines}.rs` and a new `core/src/store/merge_links.rs`, `core/src/runtime/merge_line/mod.rs`, `.claude/rules/ia-vocabulary.md` | the compile gate; the `settings_persistence` golden changes with the schema version |
| 3 | The queue: `Status::Linked`, `apply_links`, the circle check, noting a merge, the look, the wake-ups, link removal on detach, change, archive and close | `core/src/merge_line/{mod,run}.rs` and a new `links.rs` there, `core/src/runtime/merge_line/{mod,runner,view}.rs`; check the three callers of `pr_changed` in `core/src/runtime/workstreams.rs` | the `merge_line` scenarios that exist still pass |
| 4 | Commands and the feature flag | `server/src/{rpc,dispatch,agent_access}.rs`, `proto/src/lib.rs`, the server version | `cargo xtask lint` (server compat) |
| 5 | A second GitHub repository in the test tools | `e2e/src/fake_gh.rs`, `e2e/src/bin/fake_gh.rs` | the scenarios that use it still pass |
| 6 | Server scenarios (below) | `e2e/tests/merge_line.rs`, goldens, `e2e/affected.toml` | they pass, and fail when `apply_links` does nothing |
| 7 | The app reads links: the query, the card texts, the number, the sidebar, the menu, the dialog, the panel | `desktop/src/state/merge_line.rs` (`merge_foot`, `MergeCardRight`, `entry_takes_bar`, `queue_number`), `desktop/src/features/board/{merge,card,mod}.rs`, `desktop/src/features/projects/row.rs`, `desktop/src/features/changes/header.rs`, `desktop/src/{connection,events,services}.rs` | app scenario |
| 8 | The tile mark and its card | `desktop/src/features/projects/mod.rs`: `rail_slot` already takes a card in place of the name tip, as the Library tile does | app scenario |
| 9 | Captures, `.claude/skills/design-critic`, then a live check | | below |

Things to know for steps 7 and 8:
- `append_merge_menu_items` shows `Merge after` only when the own queue has a place to offer. It must also show when another project has one.
- The first card in a queue shows the queue's own state (checking the target again, held, stopped) before its own. That stays, so a link's text gives way there.
- The panel trigger's colour is fixed to the failure tone. It needs dim and amber.
- The right side of a card holds one thing. `api merged` takes the place of `fixing 1m` or the number, and `storefront waits` takes the place of `#88`. The panel has both.

**Server scenarios**
- `merge_line_links`: #420 after two pull requests in another repository. Others pass it, it keeps its place through a server restart, one merge isn't enough, and it merges after the second, which is merged by hand. A circle is refused. Unlinking lets it go.
- `merge_line_links_half_way`: the earlier one merges and the later one's check fails, then a push fixes it. Also: the earlier one closes, merges into another branch, and its project is removed. The later one waits each time.

**App scenario** in `e2e/tests/gpui_merge_line.rs`: make two links from the menu, read both boards and the tile's card, unlink from the panel, all from the keyboard.

**Live check** with `.claude/skills/verify-hyprlayer`, in the private live-test repository and a second one like it (ADR-0012). That second one doesn't exist. Ask the owner for it before step 9.

**`affected.toml`**: name the new files under `merge-line` in `verify/affected.toml` and under `merge_line` in `e2e/affected.toml`.

### Phase 2

Each repository keeps its own check command, and only the user approves it (`OnlyApprovedRuns`). The later one's check also gets a folder.

- `HL_LINKED_DIR` holds one checkout for each linked project, such as `$HL_LINKED_DIR/api`. It is set only for a linked pull request, so a check needs a fallback. Set it in `Runner::run_check` beside `HL_WORKTREE_PATH`, `HL_BRANCH` and `HL_PROJECT_PATH`.
- The later runner makes that checkout. It never uses the earlier queue's own one, which changes while that queue looks for a failure.
- It holds source only. No setup script runs in it, and `seed` copies no untracked files into it, because they can hold secrets.
- Before the earlier one merges, the folder has its combined code as its queue tests it. After, it has the target it merged into.
- The early check runs only when the later queue has nothing else to test or merge. If it passes and every earlier one then merges with exactly that code, no second check is needed. Otherwise it is checked again.
- Keep the early result with the link, not as a `Group`, so that it never holds the queue.

### Phase 3

- `add_merge_link` opens to a sitting Lead for a later pull request in a workstream it leads (`Scope::LeadsWorkstream`, `check_sitting_lead`), and `remove_merge_link` for links a Lead of that project made. #749 keeps one Lead working for each project, so "the project's Lead" is one agent.
- `join` refuses a Lead that puts a pull request with someone else's commits in the queue (`user_only`). A link that joins keeps that rule.
- The Lead's tools are in `server/src/mcp.rs`, beside `merge_line_join`.
- When a Lead finishes a handover from another project, its report can name the pull request, and the asking Lead can link to it in one step.

### Left out

Shared groups and two-way links. Reverting by itself. Links read from a pull request's text, because whoever can edit the text could hold up a merge. Links across servers. Dragging between boards. A board that shows several projects.

## Not checked yet

Nothing is built, so these are requirements and not results.

- The menu, the dialog, the panel and the tile's card work from the keyboard, and closing them returns the focus. Project tiles open their tip only on hover today, so keyboard focus is new work.
- At the smallest window the project name is cut before the number.
- A long submenu, panel or tile card scrolls.
- The model stays about as fast as today (63 configs in about 20 s). Two outside pull requests multiply its states.
- The pictures were checked in a dark theme at one window size. Only the cards were also drawn in light.
- One GitHub read for each open link each minute fits the rate limit with many links.
- A renamed or moved repository. The link stores the old name, and nobody has tried what a read then gives.
- A merge by hand is noticed late when the earlier one has no workstream and the later one isn't in its queue, because nothing looks then. It is noticed when the later one joins.

## Questions for the owner

**1. Does the earlier one wait until the later one has passed together with it?**
Proposed: no, to be confirmed by the owner. A back end would then wait for a front end, for ever if that one is stuck. The cost is that a front end that fails can be left behind.
If the answer is yes: a link holds both sides, both queues need a shared state and a rule for which gives way, `api` cards need a waiting state, and phase 2 has to come with phase 1.

**2. How does a card show a link?**
Proposed: in the card's one line (direction A), to be confirmed by the owner. It says every state in the line a card already has, and it uses a menu and a panel people know. The cost is that the other side's progress is one click away and a long project name is cut.
If the answer is the other one: only step 7 changes. Direction B is under "Rationale".

**3. Where does the app show which projects are linked?**
Proposed: a mark on each project's tile, to be confirmed by the owner. It shows from any board and works for two projects or ten.
If the answer is a button in the board's header: step 8 becomes that button with the same list, and a project's links show only on its own board.

**4. May a Lead link its own project's work without asking?**
Proposed: yes, from phase 3, to be confirmed by the owner. Such a link can only make that Lead's own work wait. A message to another Lead needs a review because it can start work there, and a link can't.
If the answer is no: a Lead's link waits for the user like a message that needs review, or phase 3 is dropped. Phases 1 and 2 stay as they are.

## Rationale

**Direction B, the other pull request as a row of its own, lost.** The card and the sidebar entry got an extra row, 26 px taller for each link, with the other one's title and state. It showed the other side's progress without a
click. It broke the one-line rule, "Merged" in that row could be read as the card's own state, and cards that grow with every link push others off the board. Its search dialog lives on as `Find a pull request…`.

**Direction C, a `2 linked PRs` button in the board's header, lost to the tile mark.** It opened the same list and is easier to notice on the board you are on. It says nothing about the other projects until you open them.

**A line that joins the tiles was dropped.** It can only join neighbours, and with several links it can't say which goes with which.

## Consequences

- Two queues can depend on each other without sharing a lock, a runner or a group.
- The queue still can't merge two repositories at once. Half way is a normal state that the app shows, not an error it hides.
- The server reads GitHub more often: one read for each open link at each look.
- A server that is downgraded while something waits stops that project's queues until it is updated again.
- AGENTS.md doesn't list this ADR, because its table says the decisions are binding. Add the row when the status changes to accepted.
