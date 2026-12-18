#!/bin/sh
# Nightly 1000-turn cadence soak (ADR-0045 B3). Each run archives
# pilot.status, pilot.report, pilot.log, turns.jsonl and summary.report under
# a fresh timestamped directory; threshold and defaults match the CI 30-turn
# smoke and AGENTS.md.
set -eu

qxfx0_bin=${QXFX0_BIN:-/usr/local/bin/qxfx0}
soak_root=${QXFX0_SOAK_ROOT:-/var/lib/qxfx0/soaks}
soak_script=${QXFX0_SOAK_SCRIPT:-/opt/qxfx0/scripts/diagnostic-soak-1000.sh}
retention_days=${QXFX0_SOAK_RETENTION_DAYS:-14}
turn_limit=${QXFX0_DIAGNOSTIC_TURNS:-1000}
interval_seconds=${QXFX0_DIAGNOSTIC_INTERVAL_SECONDS:-60}
max_response_ms=${QXFX0_MAX_RESPONSE_MS:-2000}

case "$retention_days:$turn_limit:$interval_seconds:$max_response_ms" in
    *[!0-9:]*|:*|*::*|*:)
        echo "soak retention, turns, interval and response limit must be non-negative integers" >&2
        exit 2
        ;;
esac

if [ "$retention_days" = "" ] || [ "$turn_limit" -eq 0 ] || [ "$max_response_ms" -eq 0 ]; then
    echo "soak retention is required, turns and response limit must be positive" >&2
    exit 2
fi

if [ -z "$soak_root" ] || [ "$soak_root" = "/" ]; then
    echo "Refusing to use / or an empty path as QXFX0_SOAK_ROOT" >&2
    exit 2
fi

if [ ! -x "$qxfx0_bin" ] || [ ! -f "$soak_script" ]; then
    echo "QXFX0_BIN must be executable and QXFX0_SOAK_SCRIPT must exist" >&2
    exit 2
fi

install -d -m 0700 "$soak_root"

# Keep the archive bounded by the same retention idea as backups. Only
# timestamped soak directories are ever touched.
find "$soak_root" -maxdepth 1 -type d -name 'qxfx0-soak-*' \
    -mtime "+$retention_days" -exec rm -rf -- {} +

timestamp=$(date -u +%Y%m%dT%H%M%SZ)
run_dir="$soak_root/qxfx0-soak-$timestamp"
suffix=0
while [ -e "$run_dir" ]; do
    suffix=$((suffix + 1))
    run_dir="$soak_root/qxfx0-soak-$timestamp-$suffix"
done

QXFX0_BIN="$qxfx0_bin" \
QXFX0_DIAGNOSTIC_DIR="$run_dir" \
QXFX0_DIAGNOSTIC_TURNS="$turn_limit" \
QXFX0_DIAGNOSTIC_INTERVAL_SECONDS="$interval_seconds" \
QXFX0_MAX_RESPONSE_MS="$max_response_ms" \
    /bin/sh "$soak_script"

echo "Soak archive: $run_dir"
