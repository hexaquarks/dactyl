#!/bin/sh
# Keep the renderer in this PID so Dactyl can cancel and reap it normally.
set -eu

if [ "$1" != draw ]; then
    exec "$DACTYL_BENCH_MUTOOL" "$@"
fi

if [ "$#" -ne 16 ] || [ "$1 $2 $3 $4 $5 $6 $7 $8" != "draw -q -F pnm -c rgb -b CropBox" ] ||
    [ "$9" != -w ] || [ "${11}" != -h ] || [ "${10}" != "${12}" ] ||
    [ "${13}" != -o ] || [ "${14}" != "page-%d.ppm" ]; then
    echo "Unexpected Dactyl raster command" >&2
    exit 2
fi

edge=${10}
input=${15}
page=${16}
printf '%s %s\n' "$page" "$edge" >> "$DACTYL_BENCH_RASTERS"

if [ "$DACTYL_BENCH_ENGINE" = mupdf ]; then
    exec "$DACTYL_BENCH_MUTOOL" "$@"
fi

exec "$DACTYL_BENCH_POPPLER" -f "$page" -l "$page" -singlefile -cropbox -scale-to "$edge" "$input" "page-$page"
