# Sci-fi critters: what to build

A second set of sidebar robots, with a setting to choose between the two. Nothing here is built yet. Items marked **owner** are
recommendations the owner has not confirmed.

`robots.json` holds every drawing, colour recipe and timing. `render.py OUT.png [dark|light] [set] [zoom]` draws it (needs Pillow),
so a build can be compared against it.

## The setting

- Settings > Appearance, inside the Theme card, as the last row (under Volt's Auto/Light/Dark row when that shows). Label
  `Critters`, no subtext. `ui::row` with a top border, 12 px margin above it when the Volt row is hidden.
- `ui::segmented` with `Match theme` (default), `Classic`, `Sci-fi` (**owner**: names). Left of it, 20 px gap, the four resting robots
  of the set in use: 32 px boxes, 6 px apart, colour slots 0, 2, 5, 6, in the order implementer, validator, reviewer, explorer.
- Match theme uses Sci-fi when the resolved theme is Volt, dark or light. Every other theme uses Classic, Omarchy and System included.
- One lookup, `(choice, resolved theme) -> set`, is the only place that decides. A third set is one more value there. Build only two.
- Classic is today's `critter.rs` drawing at 24 px, pixel for pixel.

## Sizes

| Set in `robots.json` | Cells | Drawn at | Use |
|---|---|---|---|
| `bust64` | 64 | 32 px on a 2x screen | recommended (**owner**) |
| `bust32` | 32 | 32 px on a 1x screen | recommended (**owner**) |
| `head48` | 48 | 24 px on a 2x screen | only if 24 px is chosen |
| `head24` | 24 | 24 px on a 1x screen | only if 24 px is chosen |

- Row height stays 50. Today: 10 left, 24 figure, 10 gap, title at 44. Sci-fi: 6 left, 32 figure, 6 gap, title at 44. The title
  must not move when the set changes. Right padding stays 10.
- One cell is one device pixel at 100% zoom. Hard edges, no smoothing, no blur or glow. At other scales use the nearest whole
  number of device pixels per cell that fits the box, and centre it; use `bust32` when `bust64` does not fit.
- `full_figures` (110 cells, resting only) stands in the middle of an empty chat. The owner has approved this. One figure, still, at
  2 device pixels per cell on a 2x screen (1 on a 1x screen), in the workstream's own kind and colour, gone at the first message.
  Shown only while the Sci-fi set is in use: Classic keeps today's empty chat. Nowhere else.

## Drawing format

- A frame is rows of letters. `.` is empty. `letters` maps a letter to an ink, `inks` maps an ink to a recipe.
- Recipes: `["mix", a, b, p]` is `a*(1-p) + b*p` per sRGB channel. `["theme", l, d]` picks `l` on a light theme, `d` on a dark one.
  `["alpha", a, o]` is `a` at opacity `o`. A plain name is another ink, a theme token (`surface`, `panel`, `panel_2`, `ink`), `white`,
  `black`, `hue` (the workstream's colour), or `light` (`surface` on a light theme, `ink` on a dark one).
- Result: near-black armour on dark themes, pale armour with a dark visor on light ones. `volt` lists the eight hues for reference;
  in the app take them and the slot from the existing `Critters`.
- `beam[tilt]` is a list of `[band, x, y, w, h]` painted over the busy frame with ink `beam<band>`.

## Poses

| Badge | Pose |
|---|---|
| Working, Background | `busy`: head turned, beam from the eye |
| Needs you | `needs_you`: lines brighter, hands up |
| Failed | `failed`: lights out, one dim line, antenna or fins drooped |
| anything else | `rest` |

Archiving and merging marks replace the figure as they do today.

## Timing

- The clock is today's: 45 steps in 9 s, 200 ms each, synced, with the same per-workstream offset. No second clock.
- Busy: `sweep[step]` is the beam's tilt, -6 to 6. Nothing else moves.
- Needs you: `raise` is the full 45-step loop drawn in the mockups: `"rest"`, then lift 9, 5, 2, 0, with two short lifts to -2.
  Recommended (**owner**): play steps 4 to 7 once when the state arrives, then hold lift 0 with no more redraws. Do not replay it on
  theme, set or scroll changes. A lift missing from a robot's `needs_you` looks the same as `"0"`.
- Rest and failed never move.
- Reduce motion: busy holds tilt 0, needs you holds lift 0.

## Cost

A `bust64` frame is about 270 to 440 rectangles against 6 to 10 today, so do not paint rectangles each frame. Make each frame one
small picture at device pixels, cache it by set, kind, pose, step, hue, theme and scale, and paint one image. Beam and hand frames
are few: 13 tilts and 5 lifts. That this costs no more than today is expected, not measured. Measure it.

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
11. Zoom, or a window moved between 1x and 2x screens: blurred or uneven cells, or the wrong grid.
12. The beam or hands reach outside the 32 px box, over the title or the row edge.
13. A theme with fewer than eight hues, or a hue close to the background: two rows alike, or lines that vanish.
14. Chosen, hovered, 180 px wide, nested and collapsed rows: clipping, or a pose that disagrees with the chip. A collapsed parent
    showing a hidden child's Needs you must take the same pose as its chip.

Motion
15. Reduce motion is on at start, or turned on midway: the robot stops on the still pose, not on whatever step it was at.
16. Needs you arrives, clears and returns quickly, or was there at start: hands play at most once for each arrival.
17. Waiting, failed or resting rows keep the window redrawing. Only busy rows may, five times a second for all of them together.

Server
18. The setting must work with no server, an old server or a remote one. It adds no RPC and needs no server version bump.
