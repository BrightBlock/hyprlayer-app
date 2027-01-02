# Critter styles (Classic, Sci-fi, Ring)

Three sidebar styles live in `hyprlayer-ui` (`crates/hyprlayer-ui/src/critter.rs`) and
`hyprlayer-desktop`, chosen under Settings > Appearance > `Critters`: Classic (24 px pixel
sprites), Sci-fi (32 px raster robots), and Ring (32 px procedurally drawn cached rings).

`critters.json` holds the Sci-fi numbers and `crates/hyprlayer-ui/assets/critters/{dark,light}/`
holds the embedded Sci-fi pictures. Ring uses no image files. `render.py OUT.png [dark|light]
[size]` draws every Sci-fi robot, state and colour as the app does (needs Pillow), so builds can be
compared against it. `render.py check` verifies the embedded Sci-fi assets.

## The setting

- Settings > Appearance, inside the Theme card, as the last row (under Volt's Auto/Light/Dark row when that shows). Label
  `Critters`, no subtext. `ui::row` with a top border, 12 px margin above it when the Volt row is hidden.
- `ui::segmented` with `Match theme` (default), `Classic`, `Sci-fi`, `Ring`. Left of it, 20 px gap, four resting previews of the
  active set: 32 px boxes, 6 px apart (colour slots 0, 2, 5, 6 in implementer, validator, reviewer, explorer order for Classic and
  Sci-fi; stage colours Implement, Validate, Plan, Ship for Ring).
- `Match theme` picks `Ring` in Volt (dark and light), and `Classic` in every other theme and Omarchy. `Sci-fi` is explicit choice only.
- One lookup, `(choice, resolved theme) -> set`, is the only place that decides.
- Classic is the original `critter.rs` drawing at 24 px, pixel for pixel.

## Ring style

- Drawn analytically into exact device-pixel cached `RenderImage`s (no embedded image files) inside the same 32 px box
  (`6 px` left padding, `6 px` gap, title at `44 px`, vertically centred with no shoulder offset). Outer ring radius `9.5 px`
  (`2 px` stroke, `21 px` diameter), centre dot radius `3.5 px` (`7 px` diameter), leaving `5.5 px` per side for soft glow.
- Colours represent the workstream's stage (`Tokens::stages` via `format::stage_color`), run through a light/dark saturation
  calibration so rings stay crisp on both dark surfaces and white:
  - **Resting and finished:** steady ring and centre dot in the stage colour.
  - **Working / background:** still base (dim ring, centre dot, dot glow) cached as a `RenderImage`, plus GPU-rotated
    monochrome SVG layers for the soft-ended lit arc and arc glow circling smoothly once per 9 s on the shared clock
    (capped at 60 fps, zero view re-renders; still under reduced motion).
  - **Needs you:** full ring and centre dot in the active theme's `bad` token with a soft glow, still (no pulse). Collapsed parents
    with a child that needs you show the same red glowing ring. The `NEEDS YOU` badge stays amber.
  - **Failed:** empty muted gray ring (`Tokens::ink_4`), no dot, no glow.
- Empty workstream chats show nothing extra with Ring (the 112 px full figure is Sci-fi only).

## Files

Embedded in `crates/hyprlayer-ui/assets/critters/` under `dark/` and `light/`, for each robot
(`implementer`, `validator`, `reviewer`, `explorer`):

| File | Holds |
|---|---|
| `<robot>-rest.png` | head and shoulders armour for `rest` and `needs_you`, 128 x 128 |
| `<robot>-rest.light.png` | body light (collar, shoulders, chest), 128 x 128 |
| `<robot>-face.light.png` | helmet light (visor/eyes/antennas/ring), 128 x 128 |
| `<robot>-busy.png` | head turned right, plain visor glass under the eyes, 128 x 128 |
| `<robot>-busy.light.png` | static non-eye light (body, collar, helmet rim, ears, antenna), 128 x 128 |
| `<robot>-busy-eyes.light.png` | open eyes or visor line, 128 x 128 |
| `<robot>-busy-closed.light.png` | closed eyes, squashed ring, or dimmed visor line (step 41), 128 x 128 |
| `<robot>-busy-glance.light.png` | left-glancing eyes/ring (steps 26–30; validator, reviewer, explorer), 128 x 128 |
| `<robot>-failed.{png,light.png}` | powered-down pose, nearly colourless, 128 x 128 |
| `<robot>-full.{png,light.png}` | the whole figure at rest, 336 x 336, for the empty chat |

Each `<name>.png` is the armour: neutral colour and real transparency. Each `.light.png` is gray: how much light each pixel
gives off. `rest.light.png` and `face.light.png` share `<robot>-rest.png`; `busy.light.png` and the eye masks share
`<robot>-busy.png` (47 PNGs per mode, 94 total). Use `dark/` on a dark theme and `light/` on a light one, by the theme's own
light flag. Ship them inside the app.

## Colour

- One set covers every hue. For each pixel and channel: `armour + light / 255 * tint`, capped at 255. Transparency is the armour's.
  For `rest`, both body and face light use the workstream hue's `tint`. For `needs_you`, body light keeps the workstream hue's
  `tint` and face light uses the active theme's `bad` token through the same `tint` rule.
- `tint` comes from the source colour in the current theme, through HSV. Dark: saturation x 1.55 (at most 1), value 1. Light:
  saturation x 1.45 (at most 1), value x 0.95. The hue itself does not change, and no extra saturation or value boost is applied.
- Take the workstream hue and its slot from the existing `Critters`, and the `needs_you` face hue from `Tokens::bad`, so every
  theme (including Omarchy) needs no new pictures. `volt` and `alert_red` in `critters.json` list the Volt reference values.
- A failed robot uses the same rule. Its pictures hold little light, so it stays nearly colourless.

## Size and place

- Row height stays 50. Today: 10 left, 24 figure, 10 gap, title at 44. Sci-fi: 6 left, 32 figure, 6 gap, title at 44. The title
  must not move when the set changes. Right padding stays 10.
- The crop is the same for every state of a robot, so nothing jumps. `crop_in_cell` records it, in pixels of the 512 px source cell:
  a 146 px head-and-shoulders square (`x = 183`, `y = 22` for the implementer so its antenna fits, `y = 36` for the other three) so
  the heads match in size across all four. The explorer's floating pods are left off the small sidebar pictures and kept on
  `explorer-full`.
- Tint the 128 px picture, then shrink it once to the exact device size (32 px at 1x, 64 at 2x) with an area-averaging filter and
  premultiplied colour. Do not let the renderer shrink it. No blur or glow is added.
- Empty chat: `<robot>-full` in a 112 px box (the figure is about 96 high), in the middle, in the workstream's own kind and colour.
  Still, gone at the first message. Only while Sci-fi is in use: Classic keeps today's empty chat. Nowhere else.

## States and motion

| Badge | Picture |
|---|---|
| Working, Background | `busy`, with the beam |
| Needs you | `rest` armour + body light in workstream hue + face light in `theme.bad` |
| Failed | `failed` |
| anything else | `rest` |

Archiving and merging marks replace the figure as they do today. The clock is today's: 45 steps in 9 s, 200 ms each, synced, with the
same per-workstream offset. No second clock.

- **Busy:** the beam sweeps and the eyes glance and blink on the same shared 45-step clock as Classic (`eyes_at`: glance at steps
  26–30, blink at step 41). Only the eye light changes; helmet lines, ears, antenna, body light and armour stay identical across
  every frame, over plain visor glass. Validator and explorer squash both eyes to a thin line on step 41 and shift left by half
  an eye width on steps 26–30; reviewer squashes and shifts its ring the same way; implementer drops its visor line to 20% on
  step 41 with no glance. The beam starts at `beam_from` (logical px in the 32 px box) and runs to the box's right edge in four
  equal bands of `tint` with `beam.opacity`, dimming to 25% during the blink and shifting left with the glance. At distance `d` it
  reaches `1 + 0.5 d` px above and below its middle; at the right edge the middle is off by `busy_tilt[step]` px, in proportion
  before that.
- **Needs you:** same crop and pose as `rest`, with every lit part of the helmet tinted from `theme.bad` and the body keeping the
  workstream's hue. Nothing moves when `Needs you` arrives or clears, and waiting rows cause no redraws.
- Rest, needs you and failed never move. No state flashes.
- **Reduce motion:** busy holds tilt 0 with open eyes.

## Cost

The app never tints or shrinks while painting. Each picture is built once at exact device pixels
from the embedded sources, cached in a bounded GPUI global (`CritterCache`, 512 entries) keyed by
kind, state/step, hue, light flag and device pixel size, and painted as one image per robot. A
workstream needs at most 21 entries: rest, needs you, failed, 13 open beam tilts, 4 glance tilts
and 1 blink frame (~16 KB each at 2x). The cache drops its GPU images whenever the theme, display
scale, zoom or active set changes.

## Ways the build can fail

Saving the choice
1. An older app reads a file with the new setting. It must be its own field in `StoredAppearance`, never a new `theme` value: older
   apps throw the whole client state away on an unknown theme. They ignore an unknown field and drop it at their next save, so the
   choice returns to Match theme after a downgrade.
2. The field is missing, the wrong type, or names a set this app does not know. It reads as Match theme and nothing else is lost.
3. The app quits during a save. The file is the old one or the new one.
4. Dev and release copies, and other computers, keep their own choice. There is one window per app, so no window sync is needed.

Changing it live
5. Theme or set changes while agents run: all rows, and the preview, change in one repaint. No blank or mixed frame, no restarted clock,
   no jump in the step.
6. The system turns dark or light with Volt on Auto. Armour and hues change together.
7. Match theme moves between Volt and another theme: the set changes, but the title x, row height, scroll and colour slot do not.
8. The Omarchy theme changes, breaks or disappears while the app is open. Match theme stays Classic; Sci-fi recolours.
9. The cache returns a picture from the old theme, hue or scale, or grows without limit after many theme changes.

Drawing
10. Classic differs from today by any pixel, size or step.
11. Zoom, or a window moved between 1x and 2x screens: a picture made for the old scale is stretched and looks soft. Or the 128 px
    picture is handed to the renderer to shrink, and the thin lines shimmer or vanish.
12. Colour is averaged without premultiplying, which puts a dark or gray fringe round the robot on a chosen row or on white.
13. The light picture is added to the wrong armour (dark with light), or is tinted twice.
14. The beam reaches outside the 32 px box, over the title or the row edge.
15. A theme with fewer than eight hues, or a hue close to the background: two rows alike, or lines that vanish.
16. Chosen, hovered, 180 px wide, nested and collapsed rows: clipping, or a pose that disagrees with the chip. A collapsed parent
    showing a hidden child's Needs you must take the same pose as its chip.

Motion
17. Reduce motion is on at start, or turned on midway: the robot stops on the still pose, not on whatever step it was at.
18. Needs you arrives, clears and returns quickly, or was there at start: pose never jumps or flashes, and face light switches cleanly between workstream hue and `theme.bad`.
19. Waiting, failed or resting rows keep the window redrawing. Only busy rows may, five times a second for all of them together.

Server
20. The setting must work with no server, an old server or a remote one. It adds no RPC and needs no server version bump.
