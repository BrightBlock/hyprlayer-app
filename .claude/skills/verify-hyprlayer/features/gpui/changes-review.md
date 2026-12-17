# Changes aside, review and ship (GPUI)

Every capture here gets [the visual checklist](README.md#visual-checklist).

**Seeding.** A bare origin, a workstream, and changes in every state. `H` is `HHOME`, and `W` and `WS` come from `create_workstream`'s answer.
```bash
$C sh $R 'git init -q --bare origin.git && git init -q -b main demo && cd demo && git config user.email e@x && git config user.name e \
  && printf "# demo\n" > README.md && git add . && git commit -qm init && git remote add origin ../origin.git && git push -q -u origin main'
$C rpc $R import_project "{\"path\":\"$H/demo\",\"branch\":null,\"directory_name\":null,\"thoughts_dir\":null,\"profile\":null,\"bootstrap_user\":null}"
$C rpc $R create_workstream "{\"project_path\":\"$H/demo\",\"title\":\"Change\",\"base\":null,\"mode\":\"isolated\",\"branch\":null,\"branch_prefix\":null}"
$C sh $R "cd $W && echo x >> README.md && echo a > a.txt && git add a.txt"            # one unstaged, one staged
$C sh $R "cd $W && echo b > b.txt && git add b.txt && git commit -qm 'add b'"          # ahead 1
$C sh $R 'git clone -q origin.git o2 && cd o2 && git -c user.name=e -c user.email=e@x commit -q --allow-empty -m up && git push -q'   # behind 1 after Fetch
```
- **Without GitHub.** A bare origin answers the PR lookup with `NotGitHub`, so no PR line shows and Ship isn't blocked.
- **The PR surfaces.** These need a GitHub-shaped remote and a `gh`, so everything marked `gh` needs one.
  - With a GitHub remote and no `gh`, Ship reads "PR status unknown: gh is not installed".
  - `crates/hyprlayer-e2e/src/bin/fake_gh.rs` can stand in. Whether the server honours a `gh` binary override is unproven.
  - A real PR uses the ADR-0012 live repo.

## Aside, toggle and resize
- **Drive.** Open the workstream. Then `key ctrl-shift-b`, drag `changes-resize`, and switch views with `aside-view:plan|goal|changes`. The view tabs show only when there is a plan or a goal.
- **Pass.** `state.shell.aside` has `{hidden, width, segments, view}`, and `ids` lists `changes`.
- **Visual.** The width clamps at its minimum and maximum. Nothing clips at the narrowest width.
- **Reach.** here.

## Panes and the header icons
- **Drive.** `changes-pane:changes|commits|files`, `changes-review`, `changes-memory`, `changes-refresh`. A folder workstream shows only Files.
- **Pass.** `state.shell.changes.pane`.
- **Reach.** here.

## Stage, unstage and the tree
- **Drive.**
  - Stage or unstage one: `change-toggle:u|s:<path>`, or all with `changes-stage-all` and `changes-unstage-all`.
  - Layout: `changes-view:list|tree`, and `change-dir:u|s:<dir>` opens a folder.
  - `click change:u:<path>` opens its diff.
  - Documents: `changes-docs-toggle` and `changes-doc:<path>`, after `attach_workstream_doc`.
- **Pass.** `state.shell.changes.unstaged` and `.staged` move. `.docs` lists the attached paths. A diff tab opens.
- **Reach.** here.

## Row menu and Discard
- **Drive.** `right_click change:u:README.md`, then `change-menu:toggle|diff|discard`, then `discard-confirm`.
- **Pass.** The file leaves `unstaged`. A failure keeps the dialog open with `discard-error`.
- **Visual.** The menu floats. The dialog is size Md.
- **Reach.** here.

## Commits and Files panes
- **Drive.** Commits: `changes-pane:commits`, then `commit:<sha>` and `commit-file:<sha>:<path>`. Files: `changes-pane:files`, then `files-dir:<path>` and `files-file:<path>`.
- **Pass.** `state.shell.changes.commits[].{sha, subject, files}`, and `.dirs["<dir>"]`. A tab opens.
- **Reach.** here.

## Memory pane
- **Drive.** `changes-memory`, then `changes-memory-file:<path>`.
- **Pass.** `changes.pane` is `memory`. With no files, it shows a "No memory yet" card.
- **Reach.** here for the empty card. File rows need `*.md` under the container's `~/.claude/projects/…`.

## Fetch, target branch and Update
- **Drive.**
  - Fetch: `changes-fetch`, and read the counts from `changes-ahead-behind`.
  - Target branch: `changes-base`, then `changes-base-refresh` and `changes-base:<short>`.
  - Update: `changes-update`. A conflict shows `changes-conflicts`.
- **Pass.**
  - Fetch: the behind count rises. The `list_all_workstreams` git block says `base.behind`.
  - Target: `item.baseBranch` changes.
  - Update: `behind` goes to 0.
- **Visual.** The branch popover is 224 px wide and lists at most 240 px. Fetch, Update and the branch change keep no running state in `state`, so check the spinner in a capture taken while it runs.
- **Reach.** here (bare origin).

## PR card, merge and CI checks
- **Drive.**
  - Attach: `changes-attach-pr`.
  - The PR: `changes-pr` opens it under record.
  - Merge: `changes-pr-merge`, then `changes-pr-merge:squash|merge|rebase`.
  - Follow-ups: `changes-pr-fix-ci` and `changes-pr-address` open a Ship tab. `changes-pr-archive` archives.
  - Checks: `changes-checks`, `changes-checks:<i>`, `changes-checks-conflict` and `changes-checks-review`.
- **Pass.** `state.shell.changes.pr` has `{number, state, merge:{can, label, reason}, merging, error}`, and `changes.checks` has `{state, count, rows}`. Opens land in `state.effects`.
- **Visual.** The merge menu is at least 176 px wide. The Merge pill spins while `merging`.
- **Reach.** `gh`. `changes-pr-card` and `changes-pr-heading` show for any git workstream.

## Commit
- **Drive.** `changes-commit`, or `ctrl-shift-enter`. The `commit` control makes the stub commit. `{"op":"fail","actionLaunch":1}` tests the failure toast.
- **Pass.** `changes.committing` goes `starting`, `rereading`, then `null`. A "Commit" tab opens, and `list_workstream_commits` grows.
- **Visual.** The button only dims while busy. Check that it shows *something* within 200 ms ([checklist](README.md#visual-checklist)).
- **Reach.** here. A real commit message needs `shared`.

## Ship
- **Drive.** `changes-ship`, or `ctrl-shift-p`. Then `ship-check-action-<0..2>`, `ship-check-cancel` and `ship-check-ship`.
- **Pass.** `changes.ship` has `{ready, blocked, livePr, shipping}`, and a "Ship" tab opens. On a bare origin, `ready` is true and a stub session starts.
- **Visual.** Size Md. The Ship buttons show `<id>:spinner` while shipping.
- **Reach.** here up to the stub session. A real push and PR need `gh`.

## Review workspace
- **Drive.** `changes-review`, or `ctrl-shift-r`.
  - The header: `review-back`, `review-mark-all`, `review-resend`, `review-plan-doc`.
  - The tree: `review-file:<path>`, `review-viewed:<path>`, and `review-filter` takes typing.
  - Grouping: `review-group-by:task|folder` and `review-group:<key>`. Tabs: `review-tab:files|plan`.
  - The diff pane: `review-prev-file`, `review-next-file`, `review-file-viewed`, `review-mode:unified|split`, `review-next` and `review-open-file`, which needs `HYPRLAYER_EDITORS`.
- **Pass.** `state.shell.review` has `{loaded, status, unsent, baseResolved, files[].{path, viewed}, selected, groupBy, tab, pane:{path, diff}, mode}`. It is `null` after `review-back`.
- **Visual.** The tree is 288 px wide. The diff fills the rest with no horizontal page scroll. A file with no line layout (binary, too large, loading or failed) that has threads or notes shows them in a strip above the diff, filled with `surface_2` at 40% (#537). It is in `state.shell.review.pane.above`; the strip itself (`review-above`) isn't tracked, so check it from a capture.
- **Reach.** here. The Plan tab and task groups need a plan session ([plan-goals.md](plan-goals.md)).

## Comments and threads
- **Drive.**
  - A comment: `diff-add:m:<n>`, type into `review-compose:line:m:<n>`, then `review-compose-send:line:m:<n>`.
  - A thread: `review-reply:<id>`, `review-resolve:<id>`, `review-edit:<id>`, and `review-delete:<id>` then `review-delete-confirm`.
  - Folded items: `review-show:<id>` and `review-hide:<id>`.
- **Pass.** `review.composers` and `pane.slots[].items[]`. Read them back with `get_review` `.comments`.
- **Visual.** The delete dialog is size Sm.
- **Reach.** here. Agent notes need the agent's MCP `comment` tool, or a stub `script`.

## Submit review
- **Drive.** `review-submit`, type into `review-summary`, `review-verdict:comment|request_changes|approve`, then `review-submit-send`.
- **Pass.** `review.submit` has `{verdict, needsSummary, sending, error}`. Then `status` reads "Changes requested" or "Approved", and the toast reads "N comments sent to Claude".
- **Visual.** A 380 px popover under Submit.
- **Reach.** here.

## Ready card and plan lifecycle
- **Drive.** A plan session with `tick-plan` and `validation-report` ([plan-goals.md](plan-goals.md)).
  - The ready card: `ready-validate-agent|inline|skip`, `ready-accept`, `ready-fix-all`, `ready-review`, `ready-ship`.
  - The lifecycle: `validate-agent|inline|skip`, `validation-fix:issue:<i>`, `validation-accept`, `lifecycle-ship`, `lifecycle-open-pr`.
- **Pass.** `state.session.ready` and `readyPhase`. `state.shell.aside.plan.lifecycle` has `{stage, badge, phase, step, findings, canShip, shipBlocked}`.
- **Visual.** The card is at most 520 px wide. Busy buttons show `<id>:spinner`.
- **Reach.** here up to Ship. Open PR and Shipped need `gh`.
