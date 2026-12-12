#!/bin/sh
# Keep the renderer in this PID so Dactyl can cancel and reap it normally.
set -eu

printf '%s %s\n' "$2" "$8" >> "$DACTYL_BENCH_RASTERS"

if [ "$DACTYL_BENCH_ENGINE" = poppler ]; then
    exec "$DACTYL_BENCH_POPPLER" "$@"
fi

if [ "$#" -ne 10 ] || [ "$1" != -f ] || [ "$3" != -l ] || [ "$2" != "$4" ] ||
    [ "$5" != -singlefile ] || [ "$6" != -cropbox ] || [ "$7" != -scale-to ]; then
    echo "Unexpected Dactyl raster command" >&2
    exit 2
fi

exec "$DACTYL_BENCH_MUTOOL" draw -q -F pnm -c rgb -b CropBox -w "$8" -h "$8" -o "${10}.ppm" "$9" "$2"
