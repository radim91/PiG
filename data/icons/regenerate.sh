#!/usr/bin/env bash
# Regenerate the raster app icons from dev.radim91.PiG.svg.
#
# The SVG is the source, but it is deliberately **not** installed: librsvg
# 2.63 stopped shipping a gdk-pixbuf loader, so a shell that rasterises icons
# through gdk-pixbuf cannot draw an SVG at all. Since hicolor's `scalable`
# directory outranks every pixel size, having one installed makes the icon
# come out blank even when correct PNGs sit beside it — measured on GNOME 51,
# where deleting the SVG is what made the icon finally appear.
#
# Run this after editing the SVG, and commit the result.
set -euo pipefail

cd "$(dirname "$0")"
src="dev.radim91.PiG.svg"
[ -f "$src" ] || { echo "missing $src" >&2; exit 1; }

for size in 16 24 32 48 64 128 256; do
    mkdir -p "${size}x${size}"
    rsvg-convert -w "$size" -h "$size" "$src" -o "${size}x${size}/dev.radim91.PiG.png"
    echo "wrote ${size}x${size}/dev.radim91.PiG.png"
done
