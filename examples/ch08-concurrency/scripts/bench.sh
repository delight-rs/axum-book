#!/usr/bin/env sh
# Compare sync vs spawn-blocking vs rayon under the same load.
# Usage: sh scripts/bench.sh
# Optional: WORKER_THREADS=2 PORT=18080 sh scripts/bench.sh

set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

WORKER_THREADS=${WORKER_THREADS:-2}
PORT=${PORT:-18080}
BASE_URL="http://127.0.0.1:${PORT}"
CONCURRENCY=${CONCURRENCY:-8}
REQUESTS=${REQUESTS:-48}
N=${N:-800000}

cargo build --release --bin ch08-concurrency --bin loadgen

SERVER_BIN="target/release/ch08-concurrency"
LOADGEN_BIN="target/release/loadgen"
if [ -f "${SERVER_BIN}.exe" ]; then SERVER_BIN="${SERVER_BIN}.exe"; fi
if [ -f "${LOADGEN_BIN}.exe" ]; then LOADGEN_BIN="${LOADGEN_BIN}.exe"; fi

WORKER_THREADS="$WORKER_THREADS" BIND_ADDR="127.0.0.1:${PORT}" \
    "$SERVER_BIN" >target/ch08-bench.log 2>&1 &
SERVER_PID=$!

cleanup() {
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
}
trap cleanup EXIT

i=0
while [ "$i" -lt 100 ]; do
    if curl -fsS -o /dev/null "${BASE_URL}/healthz" 2>/dev/null; then
        break
    fi
    i=$((i + 1))
    sleep 0.05
done

if [ "$i" -ge 100 ]; then
    echo "server did not become healthy; see target/ch08-bench.log" >&2
    exit 1
fi

run_case() {
    mode=$1
    echo
    echo "== mode=${mode} n=${N} concurrency=${CONCURRENCY} requests=${REQUESTS} workers=${WORKER_THREADS} =="
    "$LOADGEN_BIN" \
        --url "$BASE_URL" \
        --path "/demo/blocking?mode=${mode}&n=${N}" \
        --concurrency "$CONCURRENCY" \
        --requests "$REQUESTS"
}

run_case sync
run_case spawn-blocking
run_case rayon
