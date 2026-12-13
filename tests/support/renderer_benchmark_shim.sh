#!/bin/sh
# Keep the renderer in this PID so Dactyl can cancel and reap it normally.
set -eu

if [ "$#" -lt 4 ] || [ "$1 $2 $3 $4" != "draw -q -F pnm" ]; then
    exec "$DACTYL_BENCH_MUTOOL" "$@"
fi

if [ "$#" -ne 16 ] || [ "$1 $2 $3 $4 $5 $6 $7 $8" != "draw -q -F pnm -c rgb -b CropBox" ] ||
    [ "$9" != -w ] || [ "${11}" != -h ] ||
    [ "${13}" != -o ] || [ "${14}" != "page-%d.ppm" ]; then
    echo "Unexpected Dactyl raster command" >&2
    exit 2
fi

width=${10}
height=${12}
page=${16}
printf '%s %sx%s\n' "$page" "$width" "$height" >> "$DACTYL_BENCH_RASTERS"

exec "$DACTYL_BENCH_MUTOOL" "$@"
