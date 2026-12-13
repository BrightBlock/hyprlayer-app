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
- View on GitHub needs `git -C $H/thoughts remote add origin https://github.com/acme/t.git`.

## Open the Library
- **Drive.** `click rail-library` (which toggles back to Home), or `key alt-2`.
- **Pass.** `state.shell.route.page` is `library`. `state.shell.library` has `{scope, box, filters, q, sort, counts, projects, list:{total, rows}, blank, detail, sync}`, and is `null` before the first visit.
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
- **Drive.** Scope to `proj`; it syncs on its own every 60 s. `hover library-sync` shows its card, and `click library-sync` syncs now. `status-thoughts` is the status-bar copy.
- **Pass.** `library.sync` has `{syncing, label, noRemote, tone, error, status:{dirty, ahead, behind, hasRemote}}`.
- **Visual.** It spins while syncing and flashes ok after.
- **Reach.** here for a local commit: the thoughts repo has no remote, so `noRemote:true` and the button is disabled. A remote needs a bare repo as `origin` in the container.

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
