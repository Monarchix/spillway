# App icon

`icon.ico` holds seven frames, each drawn from the SVG made for that size:

| Frames | Source |
|---|---|
| 48, 64, 128, 256 px | `logo.svg` (same as `docs/assets/logo.svg`) |
| 24, 32 px | `logo-24-32.svg` (heavier arrow, simpler folder) |
| 16 px | `logo-16.svg` (snapped to whole pixels) |

To rebuild it, render each SVG to a transparent PNG at its sizes, then pack them, for
example with Pillow: `img.save("icon.ico", sizes=[...], append_images=[...])`.
