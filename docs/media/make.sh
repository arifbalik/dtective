#!/bin/sh
# Makes the docs' GIF, screenshots and command line examples from real builds. `cargo test media
# -- --ignored` draws each screen and example into an HTML page in target/media; chromium photographs
# the pages and ffmpeg turns the photos into a GIF and small PNGs. Needs the RT1170 EVK build with
# every driver class on and the TSC test build that the gallery uses. editor.png and editor-problems.png
# are VS Code windows captured by hand: the hover on DEVICE_DT_GET(TSC_NODE) in the TSC test, with the
# build name painted out, and frdm_kw41z.dts at line 150 with the Problems panel open, from the wide test
# build drivers.ieee802154.build.kw41z (devicetree syntax colours from the plorefice.devicetree extension).
# lsp-*.png are VS Code windows on the TSC test (tests/drivers/input/tsc_keys) with the TSC build behind a
# symlink named build: hovers on &tsc and st,pulse-generator-prescaler in the overlay, on DT_PROP at
# test_stm32_tsc.c:60 and on DT_PROP(node, group) at test_stm32_tsc.c:147.
set -eu
cd "$(dirname "$0")/../.."
cargo test media -- --ignored
m=$PWD/target/media
while read -r name w h; do
    chromium --headless --hide-scrollbars --force-device-scale-factor=1 --window-size="$w,$h" \
        --screenshot="$m/$name.png" "file://$m/$name.html" 2>/dev/null
done <"$m/pages.txt"
# 128 colours hold the four terminal themes; a frame stores only what changed.
quantise="split[a][b];[a]palettegen=max_colors=128:stats_mode=full[p];[b][p]paletteuse=dither=none"
ffmpeg -loglevel error -y -f concat -i "$m/hero.txt" -fps_mode vfr \
    -vf "$quantise:diff_mode=rectangle" docs/media/hero.gif
for shot in $(grep -v "^hero-" "$m/pages.txt" | cut -d" " -f1); do
    ffmpeg -loglevel error -y -i "$m/$shot.png" -vf "$quantise" "docs/media/$shot.png"
done
ls -l docs/media
