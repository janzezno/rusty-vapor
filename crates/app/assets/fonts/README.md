# Bundled fonts

| File | Source | Licence |
|---|---|---|
| `Inter-{Regular,Medium,SemiBold,Bold}.ttf` | [Inter 4.1](https://github.com/rsms/inter/releases/tag/v4.1), `extras/ttf/` | SIL OFL 1.1 (`Inter-LICENSE.txt`) |
| `lucide.ttf` | [lucide-static 1.88.0](https://www.npmjs.com/package/lucide-static), `font/lucide.ttf` | ISC (`Lucide-LICENSE.txt`) |

Both are subsets, to keep the binary small. Inter keeps Latin, Latin Extended,
Greek, Cyrillic and common punctuation; other scripts fall back to system fonts.
Lucide keeps only the icons named in `src/icons.rs`.

To add an icon: look its code point up in lucide-static's
`font/codepoints.json`, add it to `src/icons.rs`, and subset again with every
code point listed there. Lucide's ligature table doesn't parse in fontTools, and
the app doesn't use ligatures, so drop it first:

```sh
python3 -c "from fontTools.ttLib import TTFont; f = TTFont('lucide.ttf'); del f['GSUB']; f.save('lucide-nogsub.ttf')"
pyftsubset lucide-nogsub.ttf --unicodes="$(grep -o "u{[0-9a-f]*}" ../../src/icons.rs | tr -d 'u{}' | sed 's/^/U+/' | paste -sd,)" --output-file=lucide.ttf
```

Inter, for each weight:

```sh
pyftsubset Inter-Regular.ttf \
  --unicodes="U+0000-024F,U+0370-03FF,U+0400-04FF,U+1E00-1EFF,U+2000-206F,U+20AC,U+2190-21FF,U+2212,U+2022,U+00B7" \
  --layout-features='kern,liga,calt,tnum' --output-file=Inter-Regular.ttf
```
