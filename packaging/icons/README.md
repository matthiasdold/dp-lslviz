# Icons

The program icon is the [Dareplane](https://github.com/bsdlab/Dareplane) logo
(`docs/assets/favicon_dareplane_logo.svg` there), MIT License, Copyright (c)
2023 bsdlab. dp-lslviz is part of Dareplane.

| File | Made from | Used by |
|---|---|---|
| `dareplane.svg` | the original | source of the others |
| `dp-lslviz-1024.png` | the SVG at 960 px wide, centred on a transparent 1024 px square | macOS `.icns` (built in `release.yml`), the files below |
| `dp-lslviz-256.png` | the 1024 px PNG | Linux archive |
| `dp-lslviz.ico` | the 1024 px PNG, sizes 16–256 px | Windows executables (`crates/lslviz-app/build.rs`) |
| `../../crates/lslviz-app/assets/icon-128.rgba` | the 1024 px PNG, raw 128×128 RGBA | window icon (`gui::window_icon`) |
| `../../docs/assets/logo.png`, `favicon.png` | the 1024 px PNG, 128 and 48 px | documentation site |

To regenerate (ImageMagick and librsvg):

```sh
rsvg-convert -w 960 dareplane.svg -o /tmp/logo960.png
magick /tmp/logo960.png -background none -gravity center -extent 1024x1024 dp-lslviz-1024.png
magick dp-lslviz-1024.png -define icon:auto-resize=256,128,64,48,32,24,16 dp-lslviz.ico
magick dp-lslviz-1024.png -resize 256x256 dp-lslviz-256.png
magick dp-lslviz-1024.png -resize 128x128 -depth 8 RGBA:../../crates/lslviz-app/assets/icon-128.rgba
magick dp-lslviz-1024.png -resize 128x128 ../../docs/assets/logo.png
magick dp-lslviz-1024.png -resize 48x48 ../../docs/assets/favicon.png
```
