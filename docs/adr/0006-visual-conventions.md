# ADR 0006: Visual conventions — row tiers, hover, dividers, dialogs

**Status:** accepted · 2026-08-21 · amended 2026-09-24 (v4 light palette and radii, native-checkbox
`Toggle`, `SegmentedControl`, `Popover` focus trap and caret, the status bar and Settings sizes) ·
amended 2026-09-24 (the v4 type scale replaces Tailwind's; see "v4 type scale") ·
amended 2026-09-25 (archived agents moved from a dedicated view to a status-bar popover) ·
amended 2026-09-25 (v4 dark palette, status tints, elevation tokens; see "v4 dark") ·
amended 2026-09-26 (user text size via --text-scale and font families; see "Appearance scaling") ·
amended 2026-09-28 (the Agent sessions status-bar button and popover) ·
amended 2026-10-01 (remote-sync surfaces: skeleton tail, sync divider, remote chip, composer sync
line and draft guard, presence badge; see "Remote sync surfaces") ·
amended 2026-10-03 (the Workshop's three-pane shell; see "Workshop: three-pane shell") ·
amended 2026-10 (the Library's mail shell; see "Library: mail shell") ·
amended 2026-10-06 (`Dialog` gains `4xl`; the Agents editor's `Segmented` moved onto `SegmentedControl`; macOS traffic lights follow app zoom; `Popover` hover cards) ·
amended 2026-10-08 (keyboard focus is a soft fill, never a ring; see "Focus") ·
amended 2026-10-16 (no native alerts, and `useConfirm`; see "Native alerts") ·
amended 2026-11-12 (a PTY tab has only the status bar; its Restart ends the session controls) ·
amended 2026-12-26 (two-line sidebar rows with critters; see "Sidebar workstream rows") ·
amended 2026-12-26 (the keyboard cursor in a code review; see "Keyboard cursor") ·
amended 2026-12-31 (sci-fi critter set, 32px size and Critters setting; see "Sidebar workstream rows") ·
amended 2026-12-31 (Ring critter style, stage-coloured rings, and Volt Match theme default; see "Sidebar workstream rows")

## Decision

The app had never written down its row heights, hover values, dialog widths, or
icon-button sizes. The 2026-07-05 IA review called the result "undocumented
folklore." The visual-polish-v1 pass (this ADR's companion implementation)
fixed a real bug in the process — `cx()` at `src/components/ui.tsx:24-26` was a
plain `filter().join(" ")`, so a caller's `className="max-w-2xl"` lost to
`Dialog`'s own `max-w-md` base whenever Tailwind's stylesheet order favoured
the base, which is how five dialogs (three of them CLI sign-in flows embedding
an `h-80` terminal) shipped at 448px regardless of what their author wrote.
This records the vocabulary that came out of fixing it.

### `cx()` merges

`cx()` (`ui.tsx:24-26`) now delegates to `twMerge`, so a later class wins over
an earlier one in the same utility group — the same resolution Tailwind's own
cascade can't give you across a base class and a `className` override.
Reproduced with `npx vite build && grep -bo '\.max-w-md{' dist/assets/index-*.css`:
`max-w-2xl` sits at byte 15152, `max-w-3xl` at 15194, `max-w-lg` at 15919, and
`max-w-md` — `Dialog`'s base — at 15959, after all three; `mb-0` sits at 11152
and `CardTitle`'s base `mb-3` at 11436, so all ten `CardTitle className="mb-0"`
overrides (e.g. `Settings.tsx:632`, `:718`, `:781`) were dead until this
landed. Both defects are receipts for the same root cause, not two bugs.

The one workaround this obsoletes: `DropdownSelect` used to carry a
`hasWidthClass` regex to suppress its own `w-full` when a caller passed a
width. `cx()` merging correctly makes the regex redundant; it's gone, and
`w-full` is unconditional again.

### No NUL bytes in source

`ui.tsx` briefly carried a literal NUL in a React key (`DropdownSelect`'s
option key), which put ripgrep's binary-file detection between every
directory-wide search and the app's most important design file — a `rg
'pattern' src/components/` would exit 1 with no output, silently. The key now
joins group and value with U+001F (unit separator, `ui.tsx:361-364`) — same
"can't occur in a group name or option value" guarantee, without tripping
binary detection. If a composite key ever needs a separator again, use
U+001F, never `\0`.

### Row tiers

Two heights, not three: `compact` (`h-7`, 28px) and `standard` (`h-9`, 36px),
via `rowClass()` (`ui.tsx:864-883`). An earlier draft of the
implementation plan proposed a third, 48px tier for the Agents view's agent
row on the assumption it held two lines of content. It doesn't: `AgentList.tsx`'s
agent row (`:530-548`; `AgentList.tsx` no longer exists, deleted by the
sidebar-shell plan — see "Agents: sidebar shell" below) was one `text-sm`
line box (20px) inside what was a 52px (`h-13`) box — the extra 32px of
whitespace was never doing anything. Both Agents-view row kinds (folder,
`:270-273`; agent, `:544-548`) built on `rowClass({ tier: "standard", ... })`
at the time; the sidebar that replaced the table uses a different row idiom
(see "Agents: sidebar shell" below), and the app's other 36px rows (the
sidebar workstream row, `Root.tsx:2009-2019`, since replaced: see "Sidebar
workstream rows" below; the two command palettes;
`PromptLibrary`'s sidebar; `Archive`) already used that height before the
row primitive existed. Resist adding a third tier for a row that merely
*feels* crowded — check what it actually holds first, the way this one didn't.

Left unmigrated, by design, not oversight:

- **The 32px row band** — `ComposerAutocomplete.tsx`'s autocomplete row
  (`:396-398`). A third row tier would defeat the two-tier point; it stays
  hand-rolled. `Root.tsx`'s pinned-workstream row (`:1824-1838`) was the other
  until sidebar rows became two-line.
- **The multi-line rows** — `WorkstreamDocsPanel`'s doc row (~63px), the
  Library's `MailRow` (see "Library: mail shell") and the sidebar's 50px
  workstream and Lead rows (see "Sidebar workstream rows") (`ArchivedAgentsView`'s ~70px row was a
  third, until the view was deleted on 2026-09-25 in favour of the status-bar
  popover). None of these are single-line content, so the 28/36px vocabulary
  doesn't apply to them.
- **`CommitsPanel`'s 20px indent step** (`pl-[26px]`, e.g. `:41`) — see
  "Tree indent" below.
- **`Root.tsx`'s hand-tuned `pl-10`** (`style={{ paddingLeft: 40 }}` at
  `:2020`) — see "Tree indent" below.
- **Two of the three `RowSpine`-shaped literals.** `RowSpine` (`ui.tsx:1059-1061`)
  replaced the inline `<span className="absolute inset-y-0 left-0 w-[3px]
  bg-accent">` only at its one canonical call site, `Root.tsx:2035`. The
  identical literal still stands, un-migrated, at `Settings.tsx:1138` and
  `Root.tsx:1901` (the pinned row, deliberately off the row tiers per above).
  Recorded here rather than silently claiming the spine is a single mechanism
  everywhere it appears.

### Hover and selection

Two neutral hover values, split by *what kind of surface is hovering*, not by
which one happened to be more common:

- **`hover:bg-edge/50`** — list rows, except the sidebar's workstream and Lead
  rows (see "Sidebar workstream rows"). A row tints toward the divider colour.
  Baked into `rowClass()`'s `ROW_HOVER` constant (`ui.tsx:1019`), so every row
  built on it gets this for free. `AgentList`'s agent row used to hover
  `bg-panel-2` — the menu tint, on a row — before this landed; it didn't
  anymore, and `AgentList.tsx` itself is gone entirely since (see "Agents:
  sidebar shell" below) — its replacement uses the Prompts-anatomy row idiom,
  not `rowClass`.
- **`hover:bg-panel-2`** — menu items and chrome. The surface raises to the
  next level up. `ContextMenuItem` (`:871`), `IconButton` (`:749`),
  `DropdownSelect`'s options (`:385`) all use it.

`selected: "tint"` is `bg-accent/15`; `selected: "spine"` is the same tint plus
a `<RowSpine />` accent bar at the row's left edge, requiring `position:
relative` on the row (`rowClass` always emits it). The sidebar's active
workstream row and the Agents view's selected agent row both land on
`bg-accent/15` — previously `bg-accent/10` on the agent row, a small,
deliberate value change to bring the two in line. The sidebar row has since
left both for its own hue and ring (see "Sidebar workstream rows").

**Chosen rows (2026-12-31).** A row that says "you are here" in a menu, list or settings page is
`hyprlayer_ui::rows::chosen`: the 3px `accent` spine on the left edge, the `accent_soft` fill and `ink`
text. The project sidebar's rows keep their own style (see "Sidebar workstream rows"), and the row the
arrow keys are on is a cursor, not a choice.

**A third, deliberately uncollapsed hover value survives: `hover:bg-edge/60`,
for the "inline tier" of small (`h-6`/`h-7`/`h-8`) icon-only controls that sit
*inside* another surface whose own resting background is `bg-panel-2`.**
`hover:bg-panel-2` on one of these would be an invisible no-op against a
`bg-panel-2` backdrop, so they keep the divider-tinted value instead. This is
not an oversight in the two-value split above — neither the row rule nor the
menu/chrome rule claims this tier, and it was named explicitly as an exception
rather than swept, because sweeping it would mean auditing every such
control's actual resting surface one at a time for a value nobody reported as
wrong. Verified examples: `Dialog`'s close button (`ui.tsx:593`, on the
panel's `bg-panel` surface but styled as inline chrome), `RefreshButton`'s
icon-only branch (`:787`), `ScriptDock.tsx`'s Run/Configure button-group
controls (`:302`, `:476`, `:495`, `:555`, `:566`, all resting on `bg-panel-2`),
and `DocDetail.tsx`'s Reveal button in its header. A sibling,
unnamed case — `hover:bg-panel` on `AgentEditor.tsx:997`'s collaborator-remove
button — was left alone for the identical reason and is recorded here rather
than pretending the app converged on exactly two values everywhere.

Semantic tints (`hover:bg-bad/10`, `hover:bg-warn/10`, `hover:bg-warn/20`,
`hover:bg-ship/25`, `hover:bg-revise/20`, `hover:bg-accent/*`,
`hover:bg-transparent`) are out of scope entirely — they encode meaning
(danger, ship-state, an active selection), not a neutral surface step, and
collapsing them into the row/menu split would erase that meaning.
`ErrorNote`'s dismiss button (`ui.tsx:699`, `hover:bg-bad/15` against its own
`bg-bad/10` note) is one of these, not an instance of the third inline-tier
exception above, however similar its `h-6 w-6 rounded` shape looks.

### Dividers

Container-level `divide-y divide-edge/60`, never a per-row `border-b`.
`Archive.tsx:191`, `WorkstreamDocsPanel.tsx:104`, and `ArchivedAgentsView.tsx:145`
(since deleted) all use it (a fourth example, `AgentList.tsx:252`, is gone along
with the rest of that file — see "Agents: sidebar shell" below; its replacement is
gap-based, `space-y-0.5`/`space-y-4`, the dividerless camp named below, not
this one). The reason: a per-row border needs a
`last:border-b-0` or an index guard to avoid a trailing rule after the final
row, and both hacks existed independently in the tree before this — a
container-level divider can't produce a trailing rule in the first place, so
there's nothing to guard.

The one deliberate exception is the two archive popovers and the Agent
sessions popover (`ArchivedWorktreeRow.tsx`, `ArchivedAgentsPopover.tsx`,
`AgentSessionsPopover.tsx`): each row, and each empty or no-match `<p>`,
carries its own `border-t border-edge-2`. That draws a rule above every row,
including one under the filter row, and never leaves one after the last row.

"One mechanism" means *when a list wants dividers, use this one* — lists that
use gaps instead of rules (`Root`'s workstream tree, `ChangesPanel`,
`CommitsPanel`, `PromptLibrary`, the transcript) stay dividerless; that's a
different, and unrelated, layout choice.

### Sections inside a dialog

A dialog long enough to need sections gets them from
`SettingsSection` / `SectionHeading`
(`src/features/projects/settingsSection.tsx`), not from `Card`/`CardTitle`:

- The heading is `text-2xs font-semibold uppercase tracking-wider text-ink-dim`
  — the same treatment the Agents view used at the time on its table's column
  header (`AgentList.tsx:256`, since deleted — see "Agents: sidebar shell"
  below; its replacement carries the identical class string on the drilled-in
  sidebar's section label, `AgentSidebar.tsx:294`). It is
  a size step *below* the body copy it introduces, which is the point: a
  heading that matches its own prose at `text-sm font-medium` marks nothing.
- The boundary is a `border-t border-edge/60` rule run full-bleed against the
  dialog body's `p-4` inset (`-mx-4 px-4`), so it reads as structure rather
  than as an underline of the heading.
- The gap above and below that rule (`mt-5 pt-5`) is deliberately double the
  spacing used *inside* a section. The contrast is the grouping signal.

Recorded because the obvious first fix is the wrong one. `ProjectSettingsDialog`
originally sectioned with `Card`/`CardTitle`; dropping those was correct — a
card inside a dialog stacks two borders — but nothing replaced the separation
they had incidentally been carrying, and the dialog shipped as one flat wall of
text with four same-size headings 12px apart. Removing a container is not the
same as removing the need for the boundary it drew.

### Tree indent

`treeIndent(depth, base = 8)` (`src/lib/layout.ts:101-103`) returns
`base + depth * 14`. The 14px step was already what three of the app's trees
used independently; `base` stays a caller argument rather than a constant
because it encodes a real layout fact per tree — the width of whatever chrome
(a checkbox, a disclosure chevron) the row's text has to clear. Call sites:
`ChangesPanel.tsx:88`, `:201` (`base 6`), `:409`, `:433`, `:462` (`base 8`),
and the Agents sidebar's tree via `agents.ts:491`, `:506` (`base 0`) — that
caller was `AgentList.tsx` until the sidebar-shell plan replaced it with
`AgentSidebar.tsx` (see "Agents: sidebar shell" below); `agentRows()`'s own
`treeIndent` calls, and their line numbers, are unchanged.

Two trees deliberately stay off the helper:

- **`CommitsPanel`** — `paddingLeft: 6` at its top level (`:33`) and
  `pl-[26px]` for children (`:41`, `:48`, `:52`, `:56`, `:75`), a 20px step.
  `treeIndent(depth, 6)` can only produce 6 and 20 — never 26 — so expressing
  this as `treeIndent` would silently shift the child rows 6px left. It never
  used the 14px step to begin with.
- **`Root.tsx`'s workstream row** — the literal `paddingLeft: 40` (`:2020`),
  commented in place as putting the row's title on the project title's own
  x-position (trailing the header's chevron and avatar). That number is
  derived from sibling layout, not tree depth, so `treeIndent(...)` would
  misrepresent what it means. Sidebar rows now indent 16px a level instead.

### Icon buttons

Three tiers:

- **Chrome — `h-8 w-8 rounded-md`.** `IconButton` (`ui.tsx:741-755`), for a
  control that sits in a toolbar or header.
- **Inline — `h-6 w-6 rounded`.** A control that sits *inside* another
  surface: `RefreshButton`'s icon-only branch (`:787`), `Dialog`'s close
  (`:593`), `ErrorNote`'s dismiss (`:699`), and the analogous small controls
  named under "Hover and selection" above. No exported component — just the
  class pair, applied at each site (documented on `IconButton` itself,
  `:735-740`).
- **Rail — `h-8 w-8 rounded-[10px]`.** `RAIL_ICON_BASE` and `railNavClass`
  (`ui.tsx:655-662`, graduated out of `Root.tsx` by the remote-host-UI plan's
  Phase 3 so a feature component could reach them without a `routes/`
  import), for the left icon rail's Projects/Pipeline/Library buttons (Workshop is reached from Settings)
  (the host indicator, Settings gear and Scripts dock toggle moved to the status
  bar, and Archive to the header, left of the editor selector; see "v4" below). Selected state is `RAIL_ACTIVE_BAR`
  (`ui.tsx:657-659`), a left `::before` bar, not a background fill — the one
  place this vocabulary marks "active" without a fill.

Two off-scale sizes the app used to carry are gone: `h-6.5 w-6.5` (the Agents
row kebab, `AgentList.tsx:599` — that file, and the per-row kebab it drew, no
longer exist; see "Agents: sidebar shell" below — and `AgentEditor.tsx`'s
numbered step badge) both moved onto the `h-6 w-6` inline tier — `rg -n
'h-6\.5|w-6\.5' src` still returns nothing.

Two controls that *look* like they belong to this vocabulary and deliberately
don't:

- **`Root.tsx:1329`'s window mark** — an `h-7 w-7 aria-hidden` drag region
  sized to the app's logo, not a button. Resizing it risks the Linux
  titlebar layout PR #213 tuned.
- **`Toast.tsx:126`'s dismiss pill** — `h-6 rounded-full`, carrying a
  countdown label, not a square icon button. On-tier for height; its shape
  stays a pill on purpose.

### Floating panels

Two panel radii, split by what the surface *is*: `rounded-lg` for a surface
(`Card`, the `Dialog` panel, `Toast`, both command palettes — all converted
from `rounded-xl`) and `rounded-md` for a menu (`DropdownSelect`'s menu,
`ContextMenu`, `Popover`). Items inside a menu keep `rounded` — a third value,
but for an item, not a panel, and already uniform before this pass.

Every floating panel now renders at `z-50` and closes on `useEscape` — the
LIFO command stack at `src/lib/keybindings/registry.ts:64`. `Popover`
(`ui.tsx:921-980`) is the primitive: an anchored panel sibling to the
point-anchored `ContextMenu` and the listbox `DropdownSelect`, carrying the
same four things those two already needed — Escape via the shared registry,
a portal to `document.body` (so a click inside a `Field`'s `<label>` can't
re-toggle the trigger, and so the panel escapes a dialog's `backdrop-blur`),
a measure-before-paint layout effect, and a clamp into the viewport using the
one `MARGIN` constant (`ui.tsx:148`, previously duplicated as a local
`margin` inside `ContextMenu`). Ten hand-rolled panels migrated onto it; nine
of them had no Escape handler at all before this, and six were rendering at
`z-30` — below a dialog's own overlay.

`MenuItem` (`ui.tsx:985`) is `ContextMenuItem` under a name that doesn't imply
right-click, and `MenuSeparator` (`ui.tsx:990-992`) is the app's one menu
separator (`my-1 h-px bg-edge`), replacing two idioms (`my-1 border-t
border-edge` was the other) that had drifted into the tree independently.

### The Dialog API

`Dialog` (`ui.tsx:537-617`) takes `size: keyof typeof DIALOG_SIZE`
(`sm`/`md`/`lg`/`xl`/`2xl`/`3xl`/`4xl`, `ui.tsx:590-598`) instead of a `className`
width override — never hand a `Dialog` a `max-w-*` in `className`; before
`cx()` merged correctly that pattern is exactly what shipped the five
448px-wide dialogs described above. `align="top"` pins the panel near the
viewport top for a dialog whose body scrolls a long list; `seams` adds a
`border-b` under the header and a `border-t` above the footer, for a panel
running full-bleed (`padded={false}`) that still needs a visible seam against
its inset header/footer bands; `footer` renders in its own `shrink-0` band
below the body, outside the scroll region, so a long dialog's action buttons
never scroll away with the content; `padded` and `scroll` govern the body
band only. `closable` adds a × beside the title for dialogs with no footer
at all.

`ConfirmDialog` (`ui.tsx:643-675`) is the one confirm-footer shape —
dismissive action, then any `extraActions`, then the committing action —
covering the four hand-composed confirms that each reimplemented this footer
independently before it existed. `RenameWorkstreamDialog` deliberately stays
off `ConfirmDialog`: it's a `<form>` with a `type="submit"` primary action,
not a confirm, and reconsidering that would touch the app's otherwise
100%-consistent dialog button ordering, which this pass does not revisit.

### Typography

`--text-2xs` (`src/index.css:62-63`, 0.6875rem / 11px, with a paired
`--text-2xs--line-height: 1rem`) is the one named step below `text-xs`. It
replaced five arbitrary sizes that were each improvising the same idea with
no paired line-height (`text-[10px]`, `[10.5px]`, `[11px]`, `[11.5px]`) at the
sites named in the plan's ride-along scope (`ui.tsx:369`, `:398`,
`AgentList.tsx:254`, `:487` — two of the five, in a file since deleted by the
sidebar-shell plan; see "Agents: sidebar shell" below — and `Toast.tsx:129`)
plus the further sweep in
`AgentEditor.tsx` and `parts.tsx`, both now free of any `text-[Npx]` under
13px. Elsewhere in the tree, a sub-13px arbitrary size converts to `text-xs`
and a 13px-or-above arbitrary size converts to `text-sm`, by nearest named
step — applied within `ScriptDock.tsx`, `Observatory.tsx`, and `Dashboard.tsx`.

This is a scoped sweep, not an app-wide guarantee: files this plan's phases
never opened (`TranscriptView.tsx`, `SessionChat.tsx`'s remaining `text-[10/11px]`
labels, `PromptLibrary.tsx`'s, `GitPanel.tsx`'s, and many others) still carry
their own arbitrary sub-`text-sm` sizes. Converting those was never in scope
here; do not read this ADR as claiming the whole app is on `--text-2xs` now.

Deliberate, named exceptions that stay arbitrary:

- **Four `Button className="text-[12.5px]"` sites** — `Dashboard.tsx:328`,
  `:334`, `Observatory.tsx:454`, `:458`. Measured in the built stylesheet,
  `font-size:12.5px` already sits after `.text-sm` in the cascade, so these
  already won before `cx()` merged correctly; there is nothing to fix and
  converting them to `text-sm` would be a visual change nobody asked for.
- **`ScriptEditor.tsx:63`'s `text-[12.5px] leading-[22px]`** — paired with a
  hand-tuned line height for gutter alignment against line numbers. Converting
  the font size alone without the matching leading breaks that alignment.
- **`ScriptDock.tsx:524`'s Configure-menu item** — still `text-[12.5px]`,
  the one arbitrary size left in that file. It was never converted to
  `MenuItem`/`text-sm` by the `Popover` migration, unlike this ADR's
  companion plan originally assumed; it remains a plain `<button>` inside the
  Configure popover, off both the typography step and the `MenuItem`
  component.
- **`PromptHistoryStack.tsx:42`'s `text-[9px]`** — an ellipsis ("more
  prompts above") indicator smaller than `--text-2xs` itself; not part of the
  10–13.5px family this pass named.
- **`Dashboard.tsx:315`'s `text-[30px]`/`lg:text-[36px]`** — a display
  heading, not part of the sub-`text-sm` family this convention covers.

### Agents: sidebar shell

Later the same day, the `agents-sidebar-shell` plan rebuilt the Agents surface
this document describes throughout: the table (`AgentList.tsx`) is gone,
replaced by a resizable sidebar (root nav, folder/agent tree, and — once an
agent is open — a drilled-in configuration nav) beside a centered
`max-w-5xl` content column. Every citation to `AgentList.tsx` below predates
that rewrite and points at a file that no longer exists; each is annotated
in place rather than silently left dangling. `layout.ts`'s two content-pane
tier predicates, `isContentNarrow` and `isContentCompact`, existed only for
that table's column-dropping and are gone with it — `treeIndent` (see "Tree
indent" below) survives, called from the same place in `agents.ts` it always
was.

The page-column question the reverted `agents-view-page-column` plan raised —
should `/agents` cap its content width — is answered by the new layout, not
by a `max-w-*` on the page: the sidebar is a fixed-width aside and the
content column is `max-w-5xl` by construction, the same width
`PromptLibrary.tsx` and `AgentEditor.tsx` already use. Once the list is a
288px aside there is no wide table left to cap.

The new sidebar's own rows — root nav, folder/agent tree, drilled-in
configuration sections — do not build on `rowClass`. They follow the
Prompts-anatomy bordered-row pattern instead (`border-accent/30 bg-accent/10`
selected, `border-transparent … hover:bg-edge/40` otherwise,
`PromptLibrary.tsx:429-433`), matching the surface the sidebar copies its
anatomy from. This is not a gap in "Row tiers" above — `rowClass` still
governs the rest of the app's rows — it is the same second idiom
`PromptLibrary`'s own sidebar was already carrying before this note existed.

### v4: palette, radii, and the Settings and status-bar surfaces (2026-09-24)

The Redesign v4 canvas's tokens apply app-wide on the light theme. Dark and the
named themes keep their palettes.

**Palette.** Spec names map onto existing tokens rather than duplicating them:

| v4 | Token | Light |
|---|---|---|
| `--bg` / `--panel` / `--muted` | `surface` / `panel` / `panel-2` | `#f7f7f7` / `#ffffff` / `#f5f5f5` |
| `--line` / `--line-2` | `edge` / `edge-2` (new) | `#e9e9e9` / `#f0f0f0` |
| `--ink` / `--ink-2` / `--ink-3` / `--ink-4` | `ink` / `ink-2` (new) / `ink-dim` / `ink-4` (new) | `#111` / `#303030` / `#5e5e5e` / `#8a8a8a` |
| `--accent` / `--accent-soft` | `accent` / `accent-soft` (new) | `#111` / `#f0f0f0` |
| `--info` / `--ok` / `--warn` / `--bad` | `info` (new) / `ok` / `warn` / `bad` | `#206eec` / `#368813` / `#e0a400` / `#ef0028` |
| diff add / remove | `diff-add` / `diff-del` (new) | `#2c6f10` / `#c4001f` |

The new tokens are `color-mix()`es of each theme's own tokens in the base
`@theme`, tuned so the light values land exactly on the spec. `html.light`
overrides only what no mix reaches: `info`, `warn-ink`, `bad-ink`, `diff-add`,
`diff-del`, and the lighter `accent-soft`/`track` mixes. `--color-ansi-magenta`
is the first ansi slot a theme overrides, because the base aliases it to
accent, which is ink on light.

`#e0a400` is a fill. As text on white it is 2.2:1, so warning text is
`text-warn-ink` (`#7a5a00` on light, `warn` elsewhere), and every `text-warn`
was swept to it. `bad-ink` does the same for danger text. `info` is the
semantic token for information; `brand` stays for syntax, terminal and
file-icon hues.

**Radii.** `rounded-card` (5px) is Card, the Dialog panel, Popover, the
DropdownSelect menu and ContextMenu. That collapses "Floating panels"' two
panel radii into one. `rounded-control` (3px) is Button, TextInput, the
DropdownSelect trigger and options, Badge, IconButton, menu items and the
inline close/dismiss buttons. `cx()` registers both names with tailwind-merge;
unregistered, `rounded-card` would survive a caller's `rounded-none`. Left
unmigrated: Toast, the two palettes, the `rowClass` tiers, the rail
(`rounded-[10px]`).

**Typography.** `--text-3xs` (10px) joins `--text-2xs`. The `lbl` utility is
the v4 label: mono 10px, 600, uppercase, `.07em`, `ink-dim`. The v4 surfaces
(status bar, Settings popover, the Settings view, Servers) use the canvas's
exact 9.5, 10.5, 12.5, 13, 13.5 and 19px as arbitrary values, a named
exception like those under "Typography".

**Primitives.**
- `Toggle` is a native `<input type="checkbox" role="switch">` inside a
  `<label>`: 34×18 track, 12px knob, and `children` makes a whole row its
  label. Space toggles; Enter does not. `isEditableTarget` no longer counts
  checkbox, radio, button or range inputs as text entry, so a focused switch
  does not swallow bare-key shortcuts.
- `SegmentedControl` and `HarnessPicker`'s radio row share `useRovingRadio`
  (`src/lib/useRovingRadio.ts`): one tab stop, arrows move and select,
  wrapping past disabled options. The Agents editor and `CreateWorkstreamDialog.tsx` use
  `SegmentedControl`; an option's `title` becomes its tooltip.
- `Popover` gains opt-in `caret` and `trapFocus` (with `initialFocusRef`,
  `restoreFocusRef`, dialog role) through `useFocusTrap`. Tab is cycled by
  hand, because WKWebView skips buttons unless macOS keyboard navigation is
  on, and only while focus is inside the panel, so a nested DropdownSelect
  listbox keeps its own keys. There is deliberately no `focusin` guard.
- `Popover` gains `modal={false}` for hover cards (the thoughts sync failure card): no
  click-away backdrop and no Escape, which a card under a resting pointer would otherwise
  take from the composer or a terminal.
- `Button` gains `size="sm"` (`h-6`). `SettingsCard`
  (`src/components/SettingsCard.tsx`) is the v4 card: title 14px/700,
  description 12.5px `ink-dim`.
- `rowClass`'s selection tint is `bg-accent-soft` (the same colour as
  `bg-accent/15` on dark).

**Sizes recorded as exceptions.**
- The status bar is 34px (`STATUS_BAR_HEIGHT`, `src/lib/layout.ts`).
- With "Show server stats in status bar" on (machine-local, off by default), the Server button carries the host's stats after its dot: a 12px rule, then each graph 35×12 behind a 12px icon (CPU's last six samples as 5px columns with 1px gaps, memory and swap as tracks ticked on the same 5+1 rhythm; swap appears from 10% and stays until it has stayed under 5% for a full minute, or until the server changes), then the agent and workstream counts, which compact width drops. Percents live only in its tooltip and the Server menu, which widens to the Lead panel's 360px so the host meters' captions stay on one line, and whose meters skip the Lead panel's settle (`data-still-motion`).
- Its gear and the Scripts dock toggle are 26×24; the toggle trails the session controls 4px after Effort, with an `sm` icon; the permission pill 24px; a meter's track 34×4; the account button 26×26, its initials or mark 20px.
- A focused PTY tab has no bar of its own. Its Restart is icon-only, 26×24 with an `sm` icon, and ends the session controls after a divider, so the Scripts dock toggle trails Restart rather than Effort.
- The Settings nav's rows are 34px, which is not a third `rowClass` tier.
- Toast sits `STATUS_BAR_HEIGHT + 24` above the window's bottom edge.
- The header's Archive button is 26×26 beside 28×28 neighbours. Its Archived
  worktrees popover is 440px with a `0 12px 30px` shadow, and caps its own list
  at the window height, since `Popover` has no cap. Its only new tokens are
  `tag-purge-bg` and `destructive-border`; the spec's `tag-purge-text` and
  `destructive-text` are `warn-ink` and `bad-ink`.
- The status bar's Archived agents button is 24px tall and at least 26px wide,
  widening for its count. It sits between the branch and the Agent sessions button. Its
  popover opens upward and matches the Archived worktrees popover: 440px wide, a
  `0 12px 30px` shadow, its list capped at the window height.
- Inside a workstream, the Agent sessions button sits flush against the Server
  button, with no divider or gap between them and the usual divider to its left.
  It is the Archived agents button's size, icon only, and its popover opens
  upward like that one's: 440px wide, `shadow-pop`, its list capped at the
  window height.

**Icons.** Superseded by "Icons (2026-09-25)" below.

### Icons (2026-09-25)

One family, Lucide, reached only through `<Icon name size />` in
`src/components/Icon.tsx`. `name` is a semantic key in its `ICONS` registry
(`add`, `close`, `sync`, `pullRequest`…); add a key there rather than importing
a glyph. ESLint rejects `lucide-react` outside `Icon.tsx` and any inline `<svg>`
outside `BrandMark.tsx` (vendor logos, which Lucide lacks), `Logo.tsx` and
`KnowledgeGraph.tsx`.

- **Size is a tier, never a number:** `xs` 12 (chips, status bar, tool rows) ·
  `sm` 14 (inline controls) · `md` 16 (buttons, top bar) · `rail` 18 (left
  rail) · `lg` 24 (standalone). Stroke is 1.5 from 14px up and 1.8 at 12px.
- **Colour is `currentColor`.** Status icons take the status token: waiting
  `text-warn`, failed `text-bad-ink`, paused `text-ink-2`, retrying `text-ink`.
- **Icon-only buttons carry an `aria-label`.** `Icon` is `aria-hidden` unless
  given `label`.
- **GPUI hints still glyphs to the pixel grid** (`hyprlayer_ui::hint`, 2026-12-05):
  `icon()` sizes its box to whole device pixels and redraws the glyph in them, with
  strokes at least one pixel wide and straight edges snapped symmetrically about the
  centre. A gpui-component control sizes its own icon, so pass it
  `Glyph::for_control` with that size. Draw new glyphs on the same 24 grid; never `img` a raster, use
  `hyprlayer_ui::picture`.

### v4 type scale (2026-09-24)

Supersedes "Typography" above and the v4 section's `--text-3xs` and arbitrary sizes.
`src/index.css` sets `--text-*: initial`, so Tailwind's `text-xs`…`text-3xl` no longer
exist and a stray one renders at the inherited size. The twelve tokens are `text-display`,
`h1`, `h2`, `h3`, `title`, `body-lg`, `body`, `ui`, `ui-sm`, `meta`, `label` and `tag`,
each carrying its own line height, and tracking and weight where the spec fixes them.
`meta`, `label` and `tag` also set `--font-mono` and tabular nums, and `label`/`tag`
uppercase, in the base layer so an explicit utility still wins. Register a new token in
`cx()`'s tailwind-merge config, or it is read as a colour and dropped beside `text-ink`.

Families are self-hosted through Fontsource: Inter (variable) and JetBrains Mono
400/500/600, plus the Appearance alternates listed under Appearance scaling. Prose line height is
`leading-prose` (1.65). Left alone: the chord glyph `letterSpacing` in `ChordHint`,
`KeyboardSettings` and `PromptLibrary`, the logo wordmark, `ScriptEditor`'s
`leading-[22px]` gutter, inline code's relative `0.85em`, the harness-tab letter
avatars' `font-bold`, and the terminal's user-zoomable size.

The GPUI client implements the twelve tokens one to one in `hyprlayer-ui`'s `Type`, with the
same embedded faces (ADR-0013, Consequences), except `Display` and `H1`, which use the website's title
face: Michroma at 46px on a 60px line, and at 28px on a 36px line for Home's greeting. Settings' page
names use it too, at `H3`'s size; titles from the user's content (a skill, plan, agent or document) keep
`H3`'s own face. Michroma has one weight, so never bold it. Set these titles with `type_scale::title`,
which uses the Interface font for the whole line when Michroma lacks one of its letters. The Hyprlayer name
beside the logo mark is set in `fonts::WORDMARK`. The Interface and Code font picks change neither.

### v4 dark (2026-09-25)

Supersedes "Dark and the named themes keep their palettes" for Dark+. Dark+ now gets an
`html.dark` class (`applyTheme`) whose block pins the v4 dark hexes, so the named themes and
Omarchy keep deriving from the base `@theme`. The accent flips to `#ececee`; anything on it
uses `accent-ink` (v4's `--on-accent`). v4's `--ok-text`/`--bad-text` are `diff-add`/`diff-del`,
and `bad-ink` takes `--bad-text` on dark.

New tokens, each with a base derivation for the other themes: `accent-hover`, `line-strong`
(`edge` except on dark), `radio-border`, and the status tints `q-{chip-bg,chip-text,card-bg,card-border,label}`
and `fail-{chip-bg,chip-text,card-bg,card-border}`. The question and permission cards use
`q-*`, the failed exit card `fail-*`, the neutral exit card `panel` + `line-strong`.

Shadows are `shadow-sm` (small controls), `shadow-card` (status cards), `shadow-pop`
(`Popover`, menus, listbox, `BAR_POPOVER`, both archived popovers, and the Agent sessions
popover) and `shadow-ring-active`.
Tailwind inlines a literal `--shadow-*` into its utility, so each maps to a per-theme
`--elevation-*`/`--ring-active` variable instead. Dialogs keep `shadow-2xl`.

### Appearance scaling (2026-09-26)

- The twelve `--text-*` sizes are `calc(<px> * var(--text-scale, 1))`; a new token must
  follow the same form.
- `--text-scale` is set on `documentElement` by `src/lib/appearance.ts`, with presets
  0.9 / 1 / 1.12 / 1.25.
- Spacing and row tiers don't scale with text; app zoom scales everything.
- `--font-sans` and `--font-mono` may be overridden at runtime, but only with the bundled families.
- The terminal family follows the Code font selection.
- No system fonts are allowed.

### Remote sync surfaces (2026-10-01)

What a view shows of turns another client added (`docs/adr/0009-hyprlayer-server.md`).

- **Placeholders only through `Skeleton`** (`ui.tsx`). It is static at `opacity-75` while
  turns wait and shimmers (`animate-shimmer`) while they load. The transcript's tail draws
  one exchange (a prompt row and a reply row) however many turns wait, or, while the other
  device works, only "`<device>` is working…" in place of the elapsed counter. The count,
  the newest turn's age, **Load** and dismiss live in a strip across the top of the composer
  box (`bg-info/10`, the box border `border-info/40`); dismissing hides it until a later
  revision lands.
- **Motion.** `animate-shimmer` (1.4s sweep) and `animate-sync-in` (280ms fade and 4px
  rise, on pulled items only) each have a `prefers-reduced-motion` block, and the shimmer
  joins the `data-window-blurred` pause list.
- **Colour.** Sync is `info`: the composer's new-turns strip, its status line and `now` link, the "New from
  `<device>`" divider (`text-label text-info`, `bg-info/30` hairlines), the remote chip, the
  new-turns pill. The draft guard is `warn`: its card follows
  `HandoffBanner`'s (`rounded-md border border-warn/40 bg-warn/5`), the composer border turns
  `border-warn/50`. The no-sync fallback notice is
  `bg-info/10 border-info/40`.
- **Remote chip.** `bg-info/10 text-info text-tag normal-case rounded-control`, with the
  `device` icon, above another client's user message.
- **New-turns pill.** Centred `bottom-3` over the transcript, `rounded-full border-info/40
  bg-panel shadow-pop`; shown only while scrolled up after a pull added turns.
- **Presence badge.** In the pane tab strip's right cluster, before the split button; hidden
  below two viewers.

## Rationale

Every value recorded above already existed somewhere in the tree before this
pass; none were invented. The point of writing them down is that they existed
in *several* places with *small, undocumented* differences — `h-13` next to
`h-7` rows with no shared name for either, four idioms for the same margin
constant, ten dialogs each free to pick a width class that may or may not
survive Tailwind's cascade. A convention nobody wrote down can't be checked,
so each new dialog, row, or menu re-derived its own answer, and the answers
drifted (the Agents view's 15px, 41% adjacent-row-height mismatch is the
clearest symptom). This ADR is the answer key: it is a description of a
converged app, not a proposal, and every claim above was checked against the
current tree at the file:line cited rather than transcribed from an
implementation plan.

## Consequences

- Adding a new dialog means picking a `size` from the named scale, never
  reaching for a `max-w-*` `className`. `cx()` will *let* a conflicting
  `className` override win now, which is exactly the trap that shipped the
  bug this ADR opens with — the named scale exists so nobody needs to
  discover that the hard way twice.
- Adding a new row means picking `compact` or `standard` via `rowClass`
  and reaching for the module's hover/selection constants, not re-deriving a
  height or a hover class from scratch.
- Adding a new floating panel means reaching for `Popover`, not hand-rolling
  another one with its own Escape story (or lack of one) and its own z-index.
- **Explicitly out of scope, so nobody "fixes" these later:**
  - **Uneven theme-token override coverage.** The default `@theme` declares
    47 `--color-*` tokens, of which 31 are the semantic palette: `light`
    overrides all 31, `claude`/`cobalt`/`matrix` override 18, `solarized` 20.
    `src/index.css:104-110` and `:113-119` explain why — the
    stage/doc-type/activity hues deliberately inherit the Dark+ defaults on
    dark themes and are deepened only for the light surface. This is by
    design, not an oversight, and this pass added exactly one new token
    (`--text-2xs`), which is typography, not colour.

    The remaining 16 are the `--color-ansi-*` terminal slots
    (`src/index.css:143-165`), added later by the Omarchy theming work. No
    `html.<name>` block overrides any of them, and none needs to: eight are
    `var()` aliases onto semantic tokens and so follow whatever theme is
    active, and eight are fixed xterm Tango literals with no semantic
    equivalent to alias. They are not part of the design vocabulary — nothing
    in the app may use `bg-ansi-*`; they exist solely for
    `xtermThemeFromCss()` to read.
  - **The two `h-11` Library headers** (`DocDetail.tsx`'s toolbar and
    `DocRail.tsx`'s header), 4px taller than the 40px window bar. PR #213
    recorded this as known-and-left; still left.
  - **The 32px row band and the multi-line rows** — named above under "Row
    tiers." Three tiers would defeat a two-tier vocabulary.
  - **Every arbitrary sub-`text-sm` size outside the files this pass swept**
    — named above under "Typography." The convention (`--text-2xs`, then
    `text-xs`/`text-sm` by nearest step) applies going forward; it was not
    retrofitted app-wide.
  - **The third hover value, `hover:bg-edge/60`, on the inline icon-button
    tier** — named above under "Hover and selection." Not a gap in the
    two-value split; a third, deliberate value for a case the two-value split
    was never meant to cover.
  - **Two of the three `RowSpine`-shaped literals** (`Settings.tsx:1138`,
    `Root.tsx:1901`) — named above under "Row tiers." Only `Root.tsx:2035`
    runs through the `RowSpine` component.

### Motion (2026-10-01)

- **Tokens** live in `src/index.css` `@theme`: `--duration-instant` 80ms, `quick` 140ms,
  `base` 200ms, `gentle` 280ms, `slow` 400ms, `settle` 600ms (the Lead panel's host meters,
  once on mount, transform only, off under `data-still-motion` and reduced motion); `--ease-out` (entering), `--ease-in`
  (leaving), `--ease-std` (moves, resizes, and the default for every `transition-*`
  utility, which runs at `quick`). `linear` is for spinners and progress only. New motion
  uses these, never a literal duration or curve.
- **Host meters keep their own colour scale.** `--color-meter-ok`/`warn`/`bad` (and the percent's
  `meter-warn-ink`/`meter-bad-ink`) are fixed per light and dark, never the theme's `ok`: an Omarchy
  palette maps its green slot to `ok`, and some palettes have no green.
- **Overlays enter from their anchor.** `Popover`, `DropdownSelect` and `ContextMenu` use
  `animate-pop-in` (scale .96, `base`, origin at the anchor's edge); `Dialog` fades its scrim
  (`animate-fade-in`) and rises its panel (`animate-dialog-in`, 8px from .98, `gentle`).
  They have no exit animation yet: they unmount on close.
- **Press, hover, focus.** `Button` and `IconButton` press to scale .97 in `instant`, then
  settle back in `quick`. Hover and focus colours change at once (see "Composited motion
  only" below). They never transition opacity and snap when disabled: WebKit leaves stale
  paint when an animating button shifts layout (a busy spinner widening it).
- **Reduced motion.** The entrance classes become a 100ms fade; press scale is `motion-safe`.
  Spinners and the working pulses keep their own `prefers-reduced-motion` blocks.
- `animate-step-in` runs at `slow` (first-run only) and `animate-sync-in` at `gentle`.

### Composited motion only (2026-11-24)

On Linux the app runs in WebKitGTK, with or without its GPU (DMA-BUF) renderer. Without it
nothing is composited: each animated frame repaints and copies the whole window on the
webview's main thread. With it, only `transform` and `opacity` run on the compositor; every
other animated property still repaints on the main thread each frame.

- **Nothing animates except `transform` (`translate`, `rotate`, `scale`) and `opacity`.**
  This covers every `@keyframes`, every `transition` (class, stylesheet or inline style) and
  every JS loop that drives motion with `requestAnimationFrame` or a timer. There are no
  `transition-colors`, bare `transition` or `transition-all` utilities, and no transitions on
  `width`, `height`, `box-shadow`, `background-*`, `color`, `stroke-*` or `filter`. Hover
  and focus colours change at once.
- **Restyle a paint property as a composited one.** Keep a glow as a static `box-shadow` and
  pulse `opacity`. Fade a flash colour on a `::before` layer (`animate-plan-flash`). Slide a
  panel or a progress bar with `translate` inside a clipping parent instead of sizing it
  (`LeadDock`, `PlanProgressHeader`). Sweep a shimmer with `translateX` on an `::after`
  layer.
- **Animate HTML or `<svg>` boxes, not SVG children.** WebKit composites `opacity` on an
  `<svg>` element but repaints it every frame on a `<path>`, so each pulsing layer of
  `HyprlayerMark` is its own `<svg>`.
- **No motion in text.** Streaming text shows as it arrives, a running clock ticks once a
  second (`formatRunningElapsed`), and a new tab title fades in rather than typing out.
- **Endless indicators** also pause while the window is in the background. The sidebar's busy
  critters don't (see "Sidebar workstream rows").
- **Review rule.** Motion limits stay a review rule for `hyprlayer-ui` and `hyprlayer-desktop`.

### Workshop: three-pane shell (2026-10)

`/workshop` replaces `/agents` and supersedes "Agents: sidebar shell" above for layout.

- **Panes.** A fixed 220px nav (`WORKSHOP_NAV_WIDTH`), a list column (330px default, 260–480,
  persisted as `workshopListWidth`) resized through `PaneSeparator`, then the detail pane. The
  chrome lives in `src/components/workshop.tsx`; each section container renders `WorkshopFrame`.
- **Rows.** Nav section rows, nav filter rows and list rows are `list_frame::list_row`: the chosen one
  is `rows::chosen` (see "Chosen rows" under "Hover and selection"), an idle one hovers `edge/40`.
  `ListCardRow` (name + badges / description / meta) is a multi-line row outside the `rowClass`
  tiers, like the ones listed under "Row tiers".
- **Tabs.** The agent editor's sections are a horizontal `TabStrip` (`ui.tsx`), shared with the
  review workspace, replacing the drilled-in sidebar nav.
- **Narrow.** Below `NARROW_WIDTH` the nav is an overlay drawer (`narrowDrawer === "workshop"`)
  opened from the header sidebar toggle, and the list column is fixed at `SIDE_PANEL_MIN`.
- `AgentList.tsx` exists again as the Workshop's list column. It is unrelated to the table file
  "Row tiers" says was removed.

### Library: mail shell (2026-10)

`/library` is a mail view; the single `LibrarySidebar` and its by-type grouping are gone.

- **Panes.** A fixed 208px nav (`LIBRARY_NAV_WIDTH`), a list column (344px default, 280–480,
  persisted as `libraryListWidth`), the doc column, then a 300px rail (`DOC_RAIL_WIDTH`; a persisted
  `docRailWidth` wins, so only fresh profiles see 300). Nav and list render through `PaneFrame`
  (`src/components/paneFrame.tsx`), which `WorkshopFrame` also renders. Below `NARROW_WIDTH` the nav
  is an overlay drawer (`narrowDrawer === "library"`) and the list is fixed at `SIDE_PANEL_MIN`.
- **Nav rows.** `rowClass({ tier: "compact", selected: "spine" })` plus `RowSpine` on the active box
  or project, with mono `text-meta text-ink-4` counts. Projects list pins first, then the busiest
  projects up to five rows.
- **Message row.** `MailRow` is a multi-line row outside the tiers (`px-3.5 py-2.5`): selected is
  `bg-accent-soft` plus `RowSpine`, hover `hover:bg-edge/50`. The list divides with
  `divide-y divide-edge/60`. The type chip is lowercase.
- **Size exceptions.** The 28px mail avatar (two-letter `initials()` from `src/lib/format.ts`), its
  16px agent badge (neutral `bg-panel-2`, `ring-2 ring-panel`), and the 7px `info` unread dot.
- **Status pill.** `DocStatusPill` (`src/components/DocStatusPill.tsx`) is the one doc-status style,
  wherever a status renders: draft `bg-tag-draft-bg text-warn-ink`, active `bg-ok/10 text-diff-add`,
  implemented `bg-accent-soft text-ink-2`, superseded, archived and unknown values
  `bg-panel-2 text-ink-4`. `diff-add` and `warn-ink` resolve per theme, so the pills hold on dark.
- **Project picker.** A fixed 300px `Popover` with `trapFocus` and a `Kbd` footer on `bg-panel-2`
  (`↵` scopes, `⌘↵` pins); a row's hover star also pins.
- **Doc column and rail header.** The doc toolbar's width toggle is `SegmentedControl
  variant="bordered"` (`border-edge`, `accent-soft` selected segment), for a toggle sitting on a
  panel toolbar. "Written by" links quietly (`text-ink-2`, underline on hover). The rail's
  `h-11` header owns `SaveStatus`, Edit/Done and Save while the rail is open; with it closed they
  move to the toolbar, so there is one set of save controls.
- **Blank.** `LibraryBlank` replaces the whole frame only when thoughts is unconfigured or the
  unscoped count is 0. An empty scoped project keeps the frame and says so in the list.

### Focus (2026-10-08)

- **Keyboard focus is the element's hover fill, never a ring.** A control that hovers to `bg-X`
  takes `focus-visible:bg-X` (and the hover's text colour); nothing draws a `focus-visible:ring-*`
  or a focus outline. Text inputs, `Textarea` and `DropdownSelect`'s trigger mark focus with their
  border (`focus:border-ink-dim/70`). A search field's leading icon brightens instead of the field
  ringing: the wrapper is `group/search`, the icon `group-focus-within/search:text-ink`.
- **Selected rows take no focus fill.** A `focus-visible:bg-*` variant outranks the selection tint,
  and WebKit marks the focused element `:focus-visible` on every unmodified keypress, so arrow-key
  lists, which keep focus on the selected row, let the tint show it. `rowClass` adds its fill only
  when `selected` is `"none"`.
- **The base layer catches the rest.** `src/index.css` zeroes the UA focus outline and fills an
  unstyled `button`, link or `button`/`menuitem`/`option`/`tab` role with `edge/50`; any `bg-*`
  utility overrides it.
- **`Toggle` is the exception.** Its track's colour is its state, so it keeps
  `peer-focus-visible:ring-2`.
- **Slanted and straight accent buttons are also an exception.** An accent fill's hover shift is
  too faint to read as keyboard focus, so keyboard focus draws a 2px ring with a 2px gap outside
  the button (slanted for slanted buttons, rounded for straight accent buttons) at 3:1 or higher
  contrast against the ground around it (`theme::focus_ring` / `theme::ship_focus_ring`). Mouse
  clicks show no ring. Quiet and ghost straight buttons follow the hover-fill rule above.

### Native alerts (2026-10-16)

- **None.** Confirms, warnings and messages are in-app `Dialog` / confirm modals — never OS
  native alert/message boxes. File and folder pickers (`open`, `save`) are not alerts. A launch
  that cannot connect opens into the hosts recovery dialog, `runtime_in_use` included (ADR-0009).

### Sidebar workstream rows (2026-12-26)

- **Size.** Workstream and Lead rows are 50px and two-line, outside the tiers: the title and its
  marks, then a status chip and the branch and PR, or what the row wants from the user. The branch
  is the one checked out, or "detached HEAD" or "folder", as on the board's card. The chip's
  height follows the text size; the row's does not.
- **Narrow.** The title keeps 100px beside the git chip and 60px beside the pin. A row too narrow
  for that, as at the sidebar's 180px minimum, hides the mark whole rather than cutting the title.
- **Status.** The chip, the critter, the ask and the filter all read the workstream's one activity,
  where needs-you outranks failed. A collapsed parent also reads needs-you when a workstream under
  it does, and its number counts every workstream under it, as its "2 children" does.
- **Selected.** The row hue at 16% fill with a 1.5px ring in that hue, and no accent bar. The Lead
  row uses `accent` as its hue. **Hover** is `accent_soft`.
- **Critter sets and size.** Three sets exist in `crates/hyprlayer-ui/src/critter.rs`: Classic
  (24px pixel sprites, 10px left padding, 10px gap), Sci-fi (32px pre-tinted raster figures from
  `crates/hyprlayer-ui/assets/critters/{dark,light}/`, 6px left padding, 6px gap), and Ring (32px
  procedurally rendered cached rings — 21px outer diameter, 2px stroke, 7px centre dot, leaving room
  for glow — 6px left padding, 6px gap, centred vertically). All three keep the title at 44px, the
  right padding at 10px and the row height at 50px. Settings > Appearance adds a `Critters` row at
  the bottom of the Theme card (`Match theme` default, `Classic`, `Sci-fi`, `Ring`) with a
  four-item preview (32px boxes, 6px gap: colour slots 0, 2, 5, 6 for Classic and Sci-fi; stage
  colours Implement, Validate, Plan and Ship for Ring). `Match theme` chooses Ring in Volt (dark
  and light) and Classic in every other theme and Omarchy; choosing `Classic`, `Sci-fi` or `Ring`
  overrides the default on any theme. While Sci-fi is in use, an unstarted workstream chat shows
  the workstream's full resting figure in a 112px box in the centre; Classic and Ring keep an empty
  chat.
- **Critter hues** for Classic and Sci-fi are `Critters` in `crates/hyprlayer-ui/src/theme.rs`,
  handed out in turn per project and stored in client state (least-used slot among active
  workstreams, preferring one different from the rows above and below, kept for the workstream's
  life across restarts, reorders and archive/restore; eye-blink timing keeps the id hash). The
  default dark, light and Volt themes list theirs (Volt uses a muted eight-hue family); every other
  theme derives them from its palette, moving lightness until each is 3:1 on the panel and the
  selected fill. Ring instead colours resting, finished and working rows by the workstream's stage
  (`Tokens::stages`), `Needs you` by the active theme's `bad` token with a soft glow, and `Failed`
  as an empty muted gray ring (`Tokens::ink_4`) with no dot.
- **Motion.** Classic and Sci-fi busy critters animate on one shared 9s / 45-step clock (Classic
  and Sci-fi glance at steps 26–30 and blink at step 41; Sci-fi also sweeps a four-band beam that
  dims on the blink and follows the glance), redrawing five times a second however many are busy.
  Ring instead draws the dim track and dot once and rotates its lit arc and glow continuously on the
  GPU via `TimedTransformation` (one 9s turn at the display's refresh rate, with zero view re-renders). Busy
  critters hold still under reduced motion. In Sci-fi, `Needs you` lights the helmet face with the active
  theme's `bad` token (through the same tint rule) while the body keeps the workstream hue, using
  the resting pose so nothing moves; in Ring, `Needs you` shows a steady ring and dot in `bad` with
  a soft glow and no pulse. `Needs you`, `Failed` and resting rows never redraw.
- **Filter.** A 28px filter button before the header's + opens a menu of the five states with live
  counts. One state is on at a time; choosing it again clears it. While it is on, the button takes
  that chip's colours and a 32px bar under the header shows the chip, "3 of 11" and an ×. Matches
  sit at the top level, without their parents. The Lead row always stays and is not counted, and
  the open workstream keeps its row until the user leaves it, also uncounted. A project with no
  workstreams shows no bar. The filter is never saved: a restart or opening another project clears
  it.

### Keyboard cursor (2026-12-26)

- **A 3px bar on the left edge, over a wash.** Where arrow keys move through rows or cards, the
  current one carries `hyprlayer_ui::cursor::bar`. Its colours are `tokens(cx).cursor` (`bar`,
  `rest`, `wash`) in `crates/hyprlayer-ui/src/theme.rs`; Omarchy themes derive them from their
  palette. It is not a focus ring, so "Focus" above still holds.
- **Only the pane with the keys is bright.** The other pane keeps its bar in `rest` with no wash,
  so there is one bright bar on screen and it shows where the next key goes. A text box in the pane
  counts as the pane having the keys.
- **The mouse moves the same cursor.** A click puts it on the row or card it hit.
- **Rows are full width**, so the bar meets the pane's edge.
- **Scrolling follows the cursor** and leaves a margin of rows, through `cursor::reveal`, `page` and
  `bring_into_view`. It is not animated, so a held key never runs ahead of the view.
- **A confirm opens on its action button** (`dialog::ask`), arrows and Tab move between its buttons,
  and Enter presses the focused one (`dialog::Buttons`). Closing it returns focus to the pane.
- **A held key repeats movement only.** Arrows, page keys and next or previous line, change, comment
  or file repeat. Every other review command and every confirm button needs its own press
  (`hyprlayer_ui::keys::once`), and a press that closed a layer does nothing more until it is
  released (`keys::spend`).
- **Focus is always on something drawn.** A text box gets focus back when a palette or dialog over
  it closes. When its box leaves the screen for good, focus goes to the pane and the draft stays. A
  box scrolled out of view stays drawn (`DiffView::keep_drawn`).
- **Typing meant for a text box never runs as commands.** A box opened on a diff that is still
  loading opens at once and moves to its line when the diff arrives. When a key can't open its box,
  or the box goes away mid-word, quick letters that follow do nothing until typing pauses.
- **Enter in a confirm presses a primary button only on the current result.** If the check it shows
  stops being clear, focus moves to Cancel.
