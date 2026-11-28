# Layout measurements: Liked Tracks

Measured from the real app (Debug build, macOS 27, 2x Retina), run as a muted throwaway
second instance. Element frames come from the accessibility tree
(`scripts/tools/axdump.swift`). Anything AX merges, like a whole track row or the sidebar
icons, is measured from the pixels of the capture (`design/tools/clean_ax.py`). All
values are points in window coordinates, with the origin at the top left of the window.

| Capture | Appearance | Window | Sidebar size |
|---|---|---|---|
| `likes-1200x800` | light | 1200×800 | Large (this Mac's setting) |
| `likes-dark-1200x800` | dark | 1200×800 | Large |
| `likes-900x700` | light | 900×700 | Large |
| `likes-dark-900x700` | dark | 900×700 | Large |
| `likes-sidebar-medium-1200x800` | light | 1200×800 | Medium (macOS default) |

Each capture has a `.png` screenshot (2x, window only, no shadow, the display's P3
profile) and a `.json` file with the cleaned numbers. The JSON keeps raw ink segments
per row in `list.inkByRow`.

**Caveats.** The test instance runs in the background, so every capture shows an
**inactive window**:
- the sidebar selection is grey;
- the orange tint of the `glassProminent` Shuffle button is gone;
- sidebar and toolbar text is dimmed.

This Mac also uses the Graphite accent and the Large sidebar size, and wallpaper
tinting is on, which gives the dark captures their blue-grey cast. The screenshots
show the user's real library and account avatar.

## Window
- Toolbar (title bar) height: **52**.
- Traffic lights: 16×16 at y 18, x 18 / 41 / 64.
- Sidebar toggle: x 192, w 40.
- Toolbar title "Liked Tracks": 15 pt semibold (ink-width fit), x ≈ 257.

## Sidebar
| | Large | Medium |
|---|---|---|
| Width (splitter x) | **236** | 236 |
| Search field | 10, 61, 216×28 | same |
| List top | 98 | 98 |
| Item row height | **40** | **32** (small would be 24) |
| Section header row | 19, text x 14, 11 pt semibold | same |
| Gap before a section header | 13 | 13 |
| Cell inset / width | x 10 / 216 | same |
| Selection pill | x 10, w 216, row height − 1 (39 / 31), top inset 0.5 | same |
| Icon | row font size with the **large** symbol scale (15 pt), ink starts at x ≈ 17–21, ≈ 18–22 wide | 13 pt large scale, ink ≈ 16–19.5 wide |
| Text x / size | **49 / 15 pt** (selected: 15 semibold) | **47 / 13 pt** (selected: 13 semibold) |
| Badge | right edge 215, 10 pt medium, secondary colour | same |
| Account footer card | button 20, 686, 196×28 (card ≈ y 667…734, 8 pt side inset, 6 above the bar) | same |

## Page header (Liked Tracks)
- Content column: x 236, width = window − 236. The list adds an **8 pt** content inset on
  each side, so the page gutter starts at 236 + 8 + 28 = **272**.
- Title: x 272, y 76, line box 35. It is 30 pt bold; glyph ink covers y 82.5…105.5.
- Subtitle: y 115, line box 15 (12 pt callout, secondary).
- Buttons (glass, controlSize .large) are **28** tall at y 102 with 8 gaps:
  - sync: 41.5 wide
  - download: 43 wide
  - Play: 75.5 wide
  - Shuffle: 93.5 wide

  The right edge sits at window − 37, which is 28 gutter + 9.
- Filter field: box x 272, y 154, **340×28**, fill `#F2F2F2` in light (label at 6 %). The
  icon is at x 283.5 and the text at x 304.
- Sort: label at x = right − 214, pop-up **143×24** at y 156.
- Select-all row: y 190, h 48. Checkbox 20×20 at x 270; label at x 298.

## Track list rows
- Row height **48**; the first row is at y 238.
- Row content (hover box): x **262**, width = content − 53. The insets are 26 on the left
  (18 + 8) and 27 on the right.
- Inside a row, with padding 10 and spacing 12, the columns at 1200 wide are:

| Column | x (ink) | Size | Notes |
|---|---|---|---|
| Pick box | 275.5 | 13.5 ink (20 frame, 15 pt symbol) | |
| Number | right edge 345 | 12 pt, tertiary, tabular | frame `max(2,digits)*8+10` (42 for 3,732), right-aligned |
| Artwork | **358** | **38×38**, y +5, radius 4 | |
| Title | **408** | 13 pt; ink at y +10.5, h 12.5 | semibold + accent when current |
| Artist | 408 | 12 pt secondary; ink at y +28.5 | |
| Plays | icon 981, text right edge 1031.5 | 10 pt tertiary | 64 wide frame; hidden when the list is < 720 wide (900×700 capture) |
| Heart | ink 1051, 13×12 | 13 pt medium, 27 frame | visible when liked or hovered |
| Duration | right edge **1128** | 12 pt secondary tabular | 46 frame |
| More "⋯" | (hidden) 22 frame | 13 pt semibold | only on hover |

At 900×700 the row is 611 wide and the heart and duration move to 751 and 803.5.

## Player bar
- Frame y = window − 72, height **72**. The divider is a hairline at the top edge (y 728.5).
- Light colours: background `#FFFFFF`, divider `#E6E6E6`.
- Dark colours: background `#272C30`, divider `#3C4144`.
- Horizontal padding 16, spacing 16.

| Element | 1200×800 frame | Notes |
|---|---|---|
| Artwork | 16, 740, **48×48** (button 49) | radius 6 |
| Title | 76, 749, h 15 | 12 pt semibold |
| Artist | 76, 766, h 13 | 10 pt secondary |
| Heart | 264.5, 750, 28×28 | 14 pt medium |
| Shuffle / prev / play / next / repeat | x 516 / 562 / 608 / 660 / 706 | 28×28 at y 737 (shuffle 33 tall with the 4 pt "on" dot); play **34×34** at y 734, `#FF5500` |
| Elapsed / waveform / duration | 333.5 / **364** / 894; waveform 22 tall at y 772 | labels 44 wide (10 pt tabular); waveform = center width − 104 |
| Queue / EQ / Now Playing | x 918 / 956 / 994, 26×26 at y 751 | 13 pt semibold |
| AirPlay | 1023.5, 752.5, 39.5×23 | AVRoutePickerView |
| Mute / volume | 1070 (14.5) / 1094, **90×12** | the slider is hidden below 980 |

- Transport center: the column between info (280 wide) and the right cluster (230
  wide) is ≤ 640 wide and centred. At 1200 wide that puts the play button at x 625.
- At 900 wide the info stays 280 (it narrows to 200 below 860) and the right cluster
  is 120 with no slider. The waveform is 332 wide and the play button is at 513.

## Regenerating
```sh
scripts/dev-build.sh                 # Debug build
design/tools/measure-all.sh          # 5 captures → design/measurements/*.png + *.json (needs Accessibility)
design/tools/refresh.sh              # tokens.json refresh, icons, SF PNGs, generated files, check
```
