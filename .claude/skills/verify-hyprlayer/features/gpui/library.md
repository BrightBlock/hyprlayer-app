# Library and prompts (GPUI)

Every capture here gets [the visual checklist](README.md#visual-checklist).

**Seeding.** `container.sh start` already onboards a thoughts root at `<HHOME>/thoughts` and installs the `hyprlayer` CLI, and the index watches the tree.
- A git project `proj`: [projects.md](projects.md)'s seed, with `proj` for `demo`. Its `thoughts_project` is `proj`.
- A folder project `notes`: `import_local_folder`. It has no thoughts project.
- Docs:
  ```bash
  $C rpc $R create_doc '{"input":{"project_repo_path":"'$H'/proj","scope":"shared","doc_type":"plan","title":"Verify plan","date":"2026-12-12","ticket":null,"tags":[]}}'
  ```
  Take `.id` from the answer. A doc in no project uses `"scope":"global","project_repo_path":null`.
- View on GitHub needs `git -C $H/thoughts remote add origin https://github.com/acme/t.git`. That origin can't take a push, so drive [Thoughts sync](#thoughts-sync) on its bare remote first, or set the GitHub one afterwards.

## Open the Library
- **Drive.** `click rail-library` (which toggles back to Home), or `key alt-2`.
- **Pass.** `state.shell.route.page` is `library`. `state.shell.library` has `{scope, box, filters, q, sort, counts, projects, list:{total, rows}, blank, detail, sync, statusSync, create}`, and is `null` before the first visit.
- **Visual.** Three columns (`library-nav`, `library-list`, `library-detail`); `library-separator` drags. Widths survive a relaunch.
- **Reach.** here.

## Scopes (#441, #450, #464)
- **Drive.** Seed `proj` (one shared doc), `notes` and one global doc.
  1. `click projects:$H/proj`, then `key alt-2`.
  2. `key alt-2` back to Home, then `click projects:$H/notes` and `key alt-2`.
  3. On `notes`, `key alt-3`. On `proj`, `key alt-3`.
  4. From Home: `click dashboard:pill:documents`, or `dashboard:open-library`.
  5. For #450: quit, write `"last_project":""` into `<run>/client/config/native-client-state.json`, relaunch, and open the Library.
- **Pass.**
  1. `scope:"proj"`, `list.total:1`, and `library-scope-all` shows.
  2. `scope:null` and `list.total:2`, and `library-scope-all` reads 2 (#464).
  3. On `notes` nothing happens: a folder has no project docs. On `proj`, `scope:"proj"` with `breadcrumb.back.path` = `$H/proj`.
  4. `scope:null`, `box:"all"`, and every filter and `q` is `null` (#441).
  5. `scope:null`, not a scope `""` that matches nothing (#450).
- **Reach.** here.

## Boxes and the project picker
- **Drive.**
  - Boxes: `library-box:all|new|drafts|plan|research|handoff|note|pr|implemented|archived`.
  - Projects: `library-project:<name>`, or `library-scope` (or `library-all-projects`), then type into `library-picker-input` and pick `library-picker:<name|all>`.
  - The pin star has no id, so pin with `ctrl-enter`.
- **Pass.** `box`, `scope`, and `picker:{query, active, matches, options}`. A pin shows in `pinned`.
- **Visual.** A 300 px popover, at most 320 px tall.
- **Reach.** here.

## Search, filters, sort and read state
- **Drive.**
  - Search: type into `library-search`. It narrows from 3 characters.
  - Filters: `library-filter`, then a filter `library-filter-type|status|scope|author|tag` and its option `:<value>`. `library-filters-clear` clears them.
  - Sort: `library-sort`, then `library-sort:mtime|date|title`.
  - Read state: `right_click library-row:<id>`, then `library-menu:read`.
- **Pass.** `q`, `filters.*`, `sort`, and `list.rows[].unread`. Read the count back with `$C rpc $R count_docs '{"project":null,"filters":null}'`.
- **Visual.** The filter popover is 256 px wide and at most 384 tall. The sort and row menus float top-right, not under the list's scroll.
- **Reach.** here.

## Blank shelf
- **Drive.** A run before any doc: `library-blank-new`. On a git project, `library-blank:/create_plan`.
- **Pass.** `library.blank:true`. `library-blank-new` opens create, and `/create_plan` opens the new-workstream form (`state.shell.createWorkstream`).
- **Reach.** here. `library-blank-setup` has no handler, and only an unconfigured server shows it.

## New thought
- **Drive.** `click library-new` or `key ctrl-n`.
  - Fields: type into `create-doc-title`, pick `create-doc-type`, `create-doc-scope` and `create-doc-project`.
  - Submit with `create-doc-submit`.
- **Pass.** `library.create` has `{title, docType, scope, project, invalid, creating, error}`. After the submit, `detail.id` is the new doc. With only folder projects, `create-doc-no-projects` shows.
- **Visual.** Size Md, with a spinner on submit.
- **Reach.** here.

## Read, edit and save a doc
- **Drive.** `click library-row:<id>`, then `doc-width:narrow|wide`, `doc-edit`, type into `doc-editor`, and `doc-save`. After an outside change, `doc-reload` answers the conflict. `{"op":"fail","savedReads":1}` makes the read-back after a save fail.
- **Pass.** `detail` has `{loaded, mode, wide, dirty, saving, status, error, conflict}`. Read it back with `get_doc`.
- **Visual.** Save spins while saving and fades while clean.
- **Reach.** here. Don't click `doc-reveal` in socket mode: it skips `effects` and opens this machine's file manager. In ssh mode it shows `doc-reveal-dismiss` instead.

## Unsaved-changes prompt
- **Drive.** A dirty doc, then `click library-row:<other>`. Answer `doc-unsaved-cancel|discard|save`.
- **Pass.** `library.prompt` is `{state:"asking"|"saving", target}`.
- **Visual.** Size Md, with no close button.
- **Reach.** here.

## Rail: outline, properties and related
- **Drive.**
  - Rail: `library-rail-toggle`, `doc-rail-contents|properties`, `doc-contents:<i>`.
  - Properties: `fm-type|date|status|ticket|project|scope|tags|author`, with `fm-<field>:<value>`, `fm-tag-remove:<tag>` and `fm-raw-edit`.
  - Related: `fm-related-link`, then type into `fm-related-search` and pick `fm-related-pick:<docid>`.
- **Pass.** `detail` has `fields`, `edited`, `frontmatter`, `related`, `picker` and `contents`.
- **Visual.** The related picker is 320 px wide, with results at most 256 px tall.
- **Reach.** here.

## Thoughts sync
- **Seed a remote.** `init_thoughts_repo` sets none, so a fresh server shows `noRemote:true` and no sync button. Give the thoughts repo a bare `origin`:
  ```bash
  T=$(git -C $H/thoughts rev-parse --show-toplevel); git init -q --bare $H/thoughts-remote.git
  git -C $T commit -qm seed --allow-empty; git -C $T remote add origin $H/thoughts-remote.git; git -C $T push -q -u origin HEAD
  ```
  A pre-receive hook in the bare repo that prints `policy: the thoughts remote is frozen` to stderr and exits 1 makes the push refused; delete it to let pushes land again.
- **Drive.** Scope to `proj`; arriving on the Library syncs on its own at most once per 60 s, shared with the rail tile. `click library-sync` syncs now. Hovering it shows its title as a tooltip, and on a failure its card instead: `library-sync-card` with `library-sync-retry` (Retry sync, #561).
- **Pass.** `state.shell.library.sync` has `{path, hidden, syncing, flash, label, title, pending, noRemote, tone, error, card, status:{dirty, ahead, behind, hasRemote}}`. `label` reads `syncing thoughts`, `sync failed`, `thoughts · no remote`, `<n> unsynced`, `<n> to pull`, `thoughts synced` or `thoughts`. After a sync the local HEAD equals the bare repo's. A failure is kept once per project and shared with the rail tile (next): the page shows the tile's `error` without syncing again, and a sync that lands from either place clears both. `error.remedy` follows the cause (`crates/hyprlayer-core/src/error.rs`, `thoughts_sync_remedy`): a refused push says "The thoughts remote refused the push…", a push behind the remote "The remote has commits the thoughts repo lacks…", a rebase conflict "Pull in the thoughts repo and resolve the conflict there…".
- **Visual.** It spins while syncing and flashes ok after. The failure card shows the message, the remedy and git's output.
- **Reach.** here, with the bare remote above.

## Library rail tile and sync card (#552, #554, #561)
- **Drive.** On a project's page (the tile follows the shown project and is hidden on Home and on the Library page). `state.shell.library` is `null` until the Library page has been opened once, so open it once first or `statusSync` can't be read. `rail-library` opens the Library (a second click goes back). Its badge `rail-library-sync`. `hover rail-library` (about 250 ms) or `right_click rail-library` opens `rail-library-card`, with `rail-library-sync-now` ("Sync now", or "Retry sync" on a failure; absent while syncing or with no remote) and `rail-library-open`. `key escape` closes the card. Shift-F10 or the Menu key on the focused tile opens it too.
- **Pass.** `state.shell.library.statusSync` has the same shape as `sync`, for the shown project: `hidden:false` on a project page, `hidden:true` on a folder project. After `rail-library-sync-now`: `syncing:true`, then `flash:true` with `tone:"ok"` and `label:"thoughts synced"`, then `tone:"dim"`. Refused: `tone:"bad"`, `label:"sync failed"`, `error.message` holds the hook's text, the card stays open with Retry sync, and the bare repo's HEAD doesn't move. Then `click rail-library`: `sync.error` equals `statusSync.error` and `sync.syncing` stays false.
- **Visual.** The badge is a spinner while syncing, a red `!` on a failure, a green check for 2 s after a sync, the pending count (`99+` at most) with a remote, and nothing with no remote, when the tile's glyph dims instead. The 280 px card hangs beside the tile inside the window with its caret on the tile's centre, and replaces the tile's tooltip while open. The status bar has no sync item.
- **Keyboard.** `key enter` or `key space` on a focused `rail-library` does nothing over the bridge: the tile opens through GPUI's keyboard click, which fires on key-up, and `key` sends key-down only (SKILL.md). Prove it with `click`, `key alt-2` (`ctrl-2` on macOS), or on Hyprland `right_click rail-library` (it focuses the tile), `key escape`, then `{"op":"key","keystroke":"enter","mode":"compositor"}` without `focus`: `route.page` turns `library`.
- **Reach.** here. `crates/hyprlayer-e2e/tests/gpui_thoughts_sync.rs` is the scenario.

## View on GitHub
- **Drive.** With the fake `origin`, open a doc, then `click library-web-url`.
- **Pass.** Under record, `state.effects` gets `openUrl` `https://github.com/acme/t/blob/<branch>/…`.
- **Reach.** here.

## Doc tab in a workstream
- **Drive.** Open a doc from Changes → Documents, Files, or search on a workstream page. Then `doc-tab-edit`, `doc-tab-editor`, `doc-tab-save|done|cancel` and `doc-tab-reload`.
- **Pass.** The tab's `view` is `{mode, loaded, dirty, saving, status, canSave, error, conflict}`.
- **Reach.** here.

## Prompt library (Workshop → Prompts)
- **Drive.** `quick-settings:link:workshop`, then `workshop-section:prompts`. Or `key ctrl-k`, then `prompts-palette:manage`.
  - Rows: `prompt-row:builtin:commit|ship` and `prompt-row:custom:<id>`.
  - Filters: `prompt-filter:all|pinned|overrides`.
  - `prompt-library:new` adds a prompt.
- **Pass.** `state.shell.workshop.view` is `{kind:"prompts", rows, selected, filter, editor, preview, share}`. Read the result back with `get_app_settings` `.prompts.custom`.
- **Reach.** here.

## Prompt editor
- **Drive.**
  - Text: `prompt-editor:name`, `prompt-editor:body`.
  - Variables: `prompt-editor:vars`, then `prompt-var:<token>`.
  - Scope: `prompt-scope:global|<path>`, or `prompt-scope:add` then `prompt-override:<path>`.
  - Pin: `prompt-editor:pin`.
  - Chord: `prompt-chord:edit`, a `key`, then `prompt-chord:save`.
  - Built-ins: `prompt-editor:reset`. Custom: `prompt-editor:delete`, then `prompt-delete-confirm`.
- **Pass.** `editor` has `{name, body, chord, pinned, modified, overrides, recording:{candidate, conflicts}}`. A pinned prompt shows as `prompt-chip:<n>` in the composer.
- **Visual.** The menus are 176 px floats. The delete confirm is size Md.
- **Reach.** here.

## Prompt preview
- **Drive.** `prompt-preview:target`, then `prompt-preview:<ws id>`. Read `prompt-preview:text`.
- **Pass.** `view.preview` is the resolved body. Read it back with `workstream_prompt_context`.
- **Reach.** here.

## Prompt palette and runs
- **Drive.** `key ctrl-k`, then type into `prompts-palette:input` and `click prompts-palette:row:<key>`, or press Enter. A prompt with `{{input:Name}}` asks `prompt-args:field:<n>`, then `prompt-args:run`. A prompt's chord runs it too.
- **Pass.**
  - The palette: `state.shell.overlay` is `{kind:"prompts", rows:[{key, name, chord, disabled}]}`. On a clean tree, Commit and Ship read "Nothing to commit/ship right now".
  - A run: `state.shell.prompts.last.outcome` is one of `sent`, `queued`, `started`, `cancelled`, `skipped` and `failed`.
- **Visual.** The palette is 576 px wide over a backdrop, and the args dialog is size Sm.
- **Reach.** here. Ship needs `gh`.

## Export and import prompts
- **Drive.** Answer the file picker first: `{"op":"pick","path":"<run>/tmp/p.json"}`.
  - Export: `prompt-library:export`, `prompt-export:check:<id>`, then `prompt-export:run`.
  - Import: `prompt-library:import`, `prompt-import:<slug>:<resolution>`, then `prompt-import:run`.
- **Pass.** `view.share`, then the file on this machine and the toast in `state.shell.workshop.toast`.
- **Visual.** Export is size Lg and import size Xl.
- **Reach.** here.
