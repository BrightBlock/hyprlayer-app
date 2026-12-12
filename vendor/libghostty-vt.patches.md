# libghostty-vt local patches

<!-- Modified by Hyprlayer from herdr e8d7d970: patch 0007 (experimental Kitty
PNG retention) is reverted from the vendored source and its entry removed. The
verification commands below are herdr's `just` recipes and do not exist here. -->

This file tracks intentional local changes applied on top of the vendored
`libghostty-vt` source. Remove a patch only when the vendored source commit
contains the upstream behavior and the listed verification still passes.

## 0002 expose modifyOtherKeys mode through terminal data

status: active

patch: `vendor/patches/libghostty-vt/0002-expose-modify-other-keys-mode.patch`

herdr issue: none; fixes the performance regression exposed by
https://github.com/herdrdev/herdr/pull/2303

upstream discussion: not opened

upstream pr: not opened

vendored base: `44f2a44df7e8c4a0c6df3f7d872ef3d7ead88e51`

local files:

- `vendor/libghostty-vt/include/ghostty/vt/terminal.h`
- `vendor/libghostty-vt/src/terminal/c/terminal.zig`

reason: Herdr must know whether xterm modifyOtherKeys mode 2 is active to
request printable key releases from the outer terminal. The formatter API can
recover this fact only by formatting the active screen and scrollback. A typed
terminal-data query exposes the authoritative scalar without formatting or
allocation. The local query uses value 41; upstream now owns the previous
local value 33 for VT processing errors.

remove when: the vendored source exposes an equivalent scalar query for
modifyOtherKeys mode 2 and Herdr can use it without this patch.

verification:

```sh
just test-one modify_other_keys
just test-one host_report_all_supplies_printable_releases_for_event_type_only_panes
just maintenance-test
just ui-hot-path-architecture-test
```

The former grapheme-default patch is replaced by upstream's public
`GHOSTTY_TERMINAL_OPT_MODE_DEFAULT` API. Herdr configures mode 2027 through that
API and tests that RIS restores it after a child disables it. The Wuffs C-only
mirror fix from Ghostty PR 13789 is also included in this vendored base.

## 0004 fix hosted Wuffs builds

status: active

patch: `vendor/patches/libghostty-vt/0004-fix-hosted-wuffs-builds.patch`

herdr issue: none; preserves Windows cross-compilation and non-SIMD hosted builds

upstream discussion: not opened

upstream pr: not opened

vendored base: `44f2a44df7e8c4a0c6df3f7d872ef3d7ead88e51`

local files:

- `vendor/libghostty-vt/pkg/wuffs/build.zig`
- `vendor/libghostty-vt/pkg/wuffs/src/main.zig`

reason: Wuffs now needs MSVC libc headers when targeting Windows. Zig's
`--libc` configuration reaches C compilation, but the translate-c dependency
requires its own explicit configuration. Forward the same file so cross-builds
can use an actual Windows SDK instead of changing the target ABI or skipping
compilation. Native builds without a libc override are unchanged.

The no-libc Wuffs module also exports hidden weak calloc/free stubs. On hosted
Linux with SIMD disabled, those definitions override the Rust executable's
libc allocator, causing immediate allocation failures. Limit the stubs to
freestanding targets; hosted embedders resolve these symbols through libc.

remove when: upstream forwards the build's libc configuration to the Wuffs
translator and prevents hosted allocator interposition, and both Windows
cross-compilation and non-SIMD native tests pass without this patch.

verification:

```sh
LIBGHOSTTY_VT_WINDOWS_LIBC=/path/to/windows-libc.txt just windows-lint
LIBGHOSTTY_VT_SIMD=false just test-one ghostty
just maintenance-test
```

## 0005 bounded word selection for wrapped link activation

status: active

patch: `vendor/patches/libghostty-vt/0005-bounded-word-selection.patch`

herdr issue: https://github.com/herdrdev/herdr/issues/1282

upstream discussion: not opened

upstream pr: not opened; related merged PR https://github.com/ghostty-org/ghostty/pull/10132
implements URL selection in the application layer, not the libghostty C API.

vendored base: `44f2a44df7e8c4a0c6df3f7d872ef3d7ead88e51`

local files:

- `vendor/libghostty-vt/include/ghostty/vt/selection.h`
- `vendor/libghostty-vt/src/lib_vt.zig`
- `vendor/libghostty-vt/src/terminal/Screen.zig`
- `vendor/libghostty-vt/src/terminal/c/main.zig`
- `vendor/libghostty-vt/src/terminal/c/selection.zig`

reason: Ctrl+click must resolve a wrapped token beyond the visible viewport
without scanning an arbitrarily long logical line. The new, opt-in API shares
one cell-inspection budget across both directions and returns no selection on
exhaustion, never a truncated link. Its scan skips wide-character spacer cells.
The existing word-selection functions and option layouts remain unchanged;
only Herdr's link activation uses the new function.

remove when: upstream provides an equivalent bounded, wrap-aware selection API
that handles wide-character spacers, and Herdr passes the tests below using it
without this patch.

verification:

```sh
just test-one link_target
just test-one link_activation
just test-one ctrl_click
just check
```

## 0006 clear screen while preserving the cursor line

status: active

patch: `vendor/patches/libghostty-vt/0006-clear-screen-preserving-cursor-line.patch`

herdr issue: none; requested in https://github.com/herdrdev/herdr/discussions/545

upstream discussion: not opened

upstream pr: not opened

vendored base: `44f2a44df7e8c4a0c6df3f7d872ef3d7ead88e51`

local files:

- `vendor/libghostty-vt/include/ghostty/vt/terminal.h`
- `vendor/libghostty-vt/src/lib_vt.zig`
- `vendor/libghostty-vt/src/terminal/c/main.zig`
- `vendor/libghostty-vt/src/terminal/c/terminal.zig`

reason: Herdr needs an explicit screen/history clear that preserves the cursor's
visible soft-wrapped line without writing to the child or interrupting a partial
VT sequence. The new C function operates directly on the screen, leaves alternate
screens untouched, clears image placements, and marks the result dirty.

remove when: the vendored C API provides an equivalent parser-independent clear
operation preserving the visible cursor line, and Herdr passes the checks below
using it without this patch.

verification:

```sh
just test-one clear_pane
just maintenance-test
just check
```

## 0008 keep cursor hyperlink across page replacement

status: active

patch: `vendor/patches/libghostty-vt/0008-cursor-hyperlink-page-replace.patch`

herdr issue: https://github.com/herdrdev/herdr/issues/5296

upstream discussion: not opened

upstream pr: not opened

vendored base: `44f2a44df7e8c4a0c6df3f7d872ef3d7ead88e51`

local files:

- `vendor/libghostty-vt/src/terminal/Screen.zig`

reason: Moving the cursor onto another page while a hyperlink and a
non-default style are active can grow that page. Growth replaces the page,
re-adds the same heap hyperlink, and frees it. The outer move then clears
the pointer without clearing the id that replacement just installed, so
`endHyperlink` dereferences null and the server dies. The same sequence is
still present on upstream main (`cursorChangePin` around line 1606 and
`cursorPageReplaced` around line 706 at 22fa134a0). This is not the one-row
scrollback prune fixed by 65ff54c67.

The same function also crashes when style migration hits the maximum style
capacity: the page split moves the cursor again, and the nested pin change
releases hyperlink id 0 from a page that no longer holds it. The patch skips
that release when an outer pin change already released the link.

remove when: the vendored source keeps the cursor hyperlink alive across a
page replacement or page split during a pin change, and both Screen tests
below pass without this patch.

verification:

```sh
(cd vendor/libghostty-vt && zig build test-lib-vt -Dtest-filter='cursorAbsolute across a full page keeps the hyperlink')
(cd vendor/libghostty-vt && zig build test-lib-vt -Dtest-filter='cursorAbsolute keeps the hyperlink when style migration splits the page')
just maintenance-test
```

## 0009 leave kitty keyboard and XTVERSION queries unanswered

status: active

patch: `vendor/patches/libghostty-vt/0009-leave-kitty-keyboard-and-xtversion-unanswered.patch`

herdr issue: none; Hyprlayer-only

upstream discussion: not opened

upstream pr: not opened

vendored base: `44f2a44df7e8c4a0c6df3f7d872ef3d7ead88e51`

local files:

- `vendor/libghostty-vt/src/terminal/stream_terminal.zig`
- `vendor/libghostty-vt/src/terminal/c/terminal.zig` (tests only)

reason: Hyprlayer's server answers a TUI's queries for desktops that render it
with xterm.js 5.5, which encodes the keys and has no kitty keyboard protocol.
Answering `CSI ? u` tells the TUI it may push kitty flags and expect keys
xterm.js never sends, so the query goes unanswered, as xterm.js leaves it.
XTVERSION (`CSI > q`) is unanswered for the same reason: xterm.js does not
answer it, and a TUI that reads "libghostty" may pick behaviour for the wrong
terminal. Push, pop and set still change the kitty flags, which nothing in
Hyprlayer reads, so herdr's key encoder test keeps passing.
`GHOSTTY_TERMINAL_OPT_XTVERSION` has no effect while this patch is applied.
Ghostty's tests for both queries now expect no answer.

remove when: Hyprlayer's desktops encode kitty keys, or upstream offers an
option to leave these queries unanswered.

verification:

```sh
# Ghostty's own tests for both queries, against Zig's bundled musl (see 0010):
(cd vendor/libghostty-vt && zig build test-lib-vt -Dtarget=x86_64-linux-musl -Dtest-filter='xtversion')
(cd vendor/libghostty-vt && zig build test-lib-vt -Dtarget=x86_64-linux-musl -Dtest-filter='kitty_keyboard_query')
```

## 0010 count rows pushed into history, and expose the cursor shape

status: active

patch: `vendor/patches/libghostty-vt/0010-count-history-pushes-and-expose-cursor-shape.patch`

herdr issue: none; Hyprlayer-only

upstream discussion: not opened

upstream pr: not opened

vendored base: `44f2a44df7e8c4a0c6df3f7d872ef3d7ead88e51`

local files:

- `vendor/libghostty-vt/include/ghostty/vt/terminal.h`
- `vendor/libghostty-vt/src/terminal/PageList.zig`
- `vendor/libghostty-vt/src/terminal/Screen.zig`
- `vendor/libghostty-vt/src/terminal/c/terminal.zig`

reason: Hyprlayer's server writes its screen to each desktop as frames, and
each frame moves the rows the program scrolled into history since the last
one into the desktop's scrollback. Row counts can't say how many that is: the
byte cap prunes whole pages, so `total_rows` goes down as output scrolls, and a
resize reflows history into more or fewer rows. `GHOSTTY_TERMINAL_DATA_HISTORY_PUSHED`
counts every row scrolling moves from the primary screen's active area into
its history (a scroll at the bottom, a scroll above a bottom margin, and
`ED 2`'s scroll-clear), and nothing else. `HISTORY_CLEARED` counts erases of
that history (`ED 3`, RIS), so a frame can clear the desktop's scrollback too.
`CURSOR_SHAPE` reports the DECSCUSR value behind the cursor's shape and blink,
0 while the program has left them at their defaults: the render state has the
shape, but holding one per pane only for that costs about 375 KiB.

remove when: upstream exposes a monotonic history-push counter, a history
erase signal and the cursor's DECSCUSR state through the C API, and Hyprlayer
passes the checks below using them.

verification:

```sh
# The frame client's history matches the server's screen as output scrolls past pruning:
cargo nextest run -p hyprlayer-e2e -E 'binary_id(hyprlayer-e2e::shared_terminal_screen)'
# Ghostty's own tests for the new data kinds. A native x86_64-linux-gnu test
# build fails to link against a glibc whose crt1.o carries .sframe sections, so
# this runs against Zig's bundled musl:
(cd vendor/libghostty-vt && zig build test-lib-vt -Dtarget=x86_64-linux-musl -Dtest-filter='history_pushed')
(cd vendor/libghostty-vt && zig build test-lib-vt -Dtarget=x86_64-linux-musl -Dtest-filter='cursor_shape')
```
