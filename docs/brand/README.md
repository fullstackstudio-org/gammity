# Brand

The gammity identity: a petrol badge with a white lowercase "g" and a green tally light (the "on air" lamp
of a multiviewer) in the top-right corner. The wordmark is Barlow Condensed SemiBold in lowercase; the dot of the
"i" is the same tally light.

| File | Use |
| --- | --- |
| `gammity-mark.svg` | App icon, avatar, small spaces. Source of all icons. |
| `gammity-wordmark.svg`, `-dark.svg` | The word alone, for light / dark backgrounds. |
| `gammity-lockup.svg`, `-dark.svg` | Mark + wordmark, for README, docs and slides. |

## Colours

| Name | Light | Dark | Use |
| --- | --- | --- | --- |
| Petrol | `#0B6577` | `#4FB8C9` | Mark background, accent |
| Tally green | `#3DDC84` | `#3DDC84` | Tally light (mark and "i" dot) |
| Ink | `#1A2321` | `#E3E9E7` | Wordmark |

Usage: keep clear space of at least half the mark's height around the lockup, do not recolour the tally light,
do not stretch or add effects. Below 24 px use the mark alone. The mark keeps its petrol in dark mode.

## Regenerating

All assets are generated; do not edit the wordmark paths or icons by hand.

```sh
cd ui
npm ci
npm run brand            # everything
npm run brand:wordmark   # docs/brand/gammity-wordmark*.svg, gammity-lockup*.svg, ui/src/lib/brand-wordmark.ts
npm run brand:icons      # ui/public favicon.svg/.ico, apple-touch-icon.png, icon-192/512.png, site.webmanifest
```

The wordmark outlines come from `@fontsource/barlow-condensed` (SemiBold, latin) via `opentype.js`; the scripts live
in `scripts/brand/`. `gammity-mark.svg` is the only hand-drawn source.
