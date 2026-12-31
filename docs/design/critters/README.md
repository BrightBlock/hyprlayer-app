# Sci-fi critters

A second set of sidebar robots, built into `hyprlayer-ui` (`crates/hyprlayer-ui/src/critter.rs`) and
`hyprlayer-desktop`, with a `Critters` setting to choose between them and the classic set.

`critters.json` holds the numbers and `crates/hyprlayer-ui/assets/critters/{dark,light}/` holds the
embedded pictures. `render.py OUT.png [dark|light] [size]` draws every robot, state and colour as
the app does (needs Pillow), so builds can be compared against it. `render.py check` verifies the
embedded assets.

## The setting

- Settings > Appearance, inside the Theme card, as the last row (under Volt's Auto/Light/Dark row when that shows). Label
  `Critters`, no subtext. `ui::row` with a top border, 12 px margin above it when the Volt row is hidden.
- `ui::segmented` with `Match theme` (default), `Classic`, `Sci-fi`. Left of it, 20 px gap, the four resting robots of the set in use:
  32 px boxes, 6 px apart, colour slots 0, 2, 5, 6, in the order implementer, validator, reviewer, explorer.
- Match theme uses Sci-fi when the resolved theme is Volt, dark or light. Every other theme uses Classic, Omarchy and System included.
- One lookup, `(choice, resolved theme) -> set`, is the only place that decides. A third set is one more value there. Build only two.
- Classic is today's `critter.rs` drawing at 24 px, pixel for pixel.

## Files

Embedded in `crates/hyprlayer-ui/assets/critters/` under `dark/` and `light/`, for each robot
(`implementer`, `validator`, `reviewer`, `explorer`):

| File | Holds |
|---|---|
| `<robot>-rest`, `-busy`, `-failed` | head and shoulders, 128 x 128 |
| `<robot>-needs_you` | the same without arms, 128 x 128 |
| `<robot>-hands` | the raised arms alone, 128 x 128, drawn behind `needs_you` |
| `<robot>-full` | the whole figure at rest, 336 x 336, for the empty chat |

Each comes as two pictures. `<name>.png` is the armour: neutral colour and real transparency. `<name>.light.png` is gray: how much
light each pixel gives off. Use `dark/` on a dark theme and `light/` on a light one, by the theme's own light flag. Ship them inside
the app.

## Colour

- One set covers every hue. For each pixel and channel: `armour + light / 255 * tint`, capped at 255. Transparency is the armour's.
- `tint` comes from the workstream's hue in the current theme, through HSV. Dark: saturation x 1.55 (at most 1), value 1. Light:
  saturation x 1.45 (at most 1), value x 0.95. The hue itself does not change.
- Take the hue and its slot from the existing `Critters`, so a theme with other hues, or fewer, needs no new pictures. `volt` in
  `critters.json` lists the eight Volt hues for reference.
- A failed robot uses the same rule. Its pictures hold little light, so it is almost neutral.

## Size and place

- Row height stays 50. Today: 10 left, 24 figure, 10 gap, title at 44. Sci-fi: 6 left, 32 figure, 6 gap, title at 44. The title
  must not move when the set changes. Right padding stays 10.
- The crop is the same for every state of a robot, so nothing jumps. `crop_in_cell` records it, in pixels of the 512 px source cell.
  The explorer's square is slightly larger, so its pods fit and its head matches the others.
- Tint the 128 px picture, then shrink it once to the exact device size (32 px at 1x, 64 at 2x) with an area-averaging filter and
  premultiplied colour. Do not let the renderer shrink it. No blur or glow is added.
- Empty chat: `<robot>-full` in a 112 px box (the figure is about 96 high), in the middle, in the workstream's own kind and colour.
  Still, gone at the first message. Only while Sci-fi is in use: Classic keeps today's empty chat. Nowhere else.

## States and motion

| Badge | Picture |
|---|---|
| Working, Background | `busy`, with the beam |
| Needs you | `needs_you` over `hands` |
| Failed | `failed` |
| anything else | `rest` |

Archiving and merging marks replace the figure as they do today. The clock is today's: 45 steps in 9 s, 200 ms each, synced, with the
same per-workstream offset. No second clock.

- **Busy:** only the beam moves. It starts at `beam_from` (logical px in the 32 px box) and runs to the box's right edge in four equal
  bands of `tint` with `beam.opacity`. At distance `d` it reaches `1 + 0.5 d` px above and below its middle. The middle is tilted:
  at the right edge it is off by `busy_tilt[step]` px, in proportion before that.
- **Needs you:** when the state arrives, draw `hands` lower by `hands_drop` (10, 5, 2, 0 px), one step each, clipped to the box, then
  hold with no more redraws. They come up from behind the shoulders. Do not replay it on theme, set or scroll changes. A row that
  already needed you when the app started shows the last step at once.
- Rest and failed never move. No state flashes.
- **Reduce motion:** busy holds tilt 0, needs you holds drop 0.

## Cost

The app never tints or shrinks while painting. Each picture is built once at exact device pixels
from the embedded sources, cached in a bounded GPUI global (`CritterCache`, 512 entries) keyed by
kind, state/step, hue, light flag and device pixel size, and painted as one image per robot. A
workstream needs at most 19 entries: rest, failed, 4 of needs you and 13 beam tilts (~16 KB each at
2x). The cache drops its GPU images whenever the theme, display scale, zoom or active set changes.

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
14. The beam or the rising hands reach outside the 32 px box, over the title or the row edge.
15. A theme with fewer than eight hues, or a hue close to the background: two rows alike, or lines that vanish.
16. Chosen, hovered, 180 px wide, nested and collapsed rows: clipping, or a pose that disagrees with the chip. A collapsed parent
    showing a hidden child's Needs you must take the same pose as its chip.

Motion
17. Reduce motion is on at start, or turned on midway: the robot stops on the still pose, not on whatever step it was at.
18. Needs you arrives, clears and returns quickly, or was there at start: hands play at most once for each arrival.
19. Waiting, failed or resting rows keep the window redrawing. Only busy rows may, five times a second for all of them together.

Server
20. The setting must work with no server, an old server or a remote one. It adds no RPC and needs no server version bump.
