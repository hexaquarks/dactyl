#!/bin/sh
# Keep the renderer in this PID so Dactyl can cancel and reap it normally.
set -eu

if [ "$#" -ne 10 ] || [ "$1" != -f ] || [ "$3" != -l ] || [ "$2" != "$4" ] ||
    [ "$5" != -singlefile ] || [ "$6" != -cropbox ] || [ "$7" != -scale-to ]; then
    echo "Unexpected Dactyl raster command" >&2
    exit 2
fi

page=$2
edge=$8
input=$9
output=${10}
printf '%s %s\n' "$page" "$edge" >> "$DACTYL_BENCH_RASTERS"

if [ "$DACTYL_BENCH_ENGINE" = poppler ]; then
    exec "$DACTYL_BENCH_POPPLER" "$@"
fi

exec "$DACTYL_BENCH_MUTOOL" draw -q -F pnm -c rgb -b CropBox -w "$edge" -h "$edge" -o "$output.ppm" "$input" "$page"
