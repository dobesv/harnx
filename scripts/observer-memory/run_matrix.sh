#!/usr/bin/env bash
# Run serialized cases. Direct loopback, eight CPUs for all children, fresh broker/server per case.
set -uo pipefail
: "${NATS_SERVER_BIN:?exact paired broker binary}"
: "${HEAP_SAMPLE:?compiled heap_sample.so}"
here=$(cd -- "$(dirname -- "$0")" && pwd)
server=$(realpath "${1:-$here/harnx-serve}")
worker=$(realpath "${2:-$here/harnx-worker}")
out=$(realpath -m "${3:?output root (must not exist)}")
cpuset=${CPUSET:-0-7}
mkdir "$out" || exit
failed=0
probe() {
    local id=$1
    shift
    local cmd=(taskset -c "$cpuset" python3 "$here/measure.py" --server "$server" --worker "$worker"
               --out "$out/$id" --nats "$NATS_SERVER_BIN" --heap "$HEAP_SAMPLE" --stall-sec 8 "$@")
    if [[ ${OBSERVER_REQUIRE_RESOURCES:-0} == 1 ]]; then cmd+=(--require-resources); fi
    printf '%q ' "${cmd[@]}" >> "$out/commands.sh"
    printf '\n' >> "$out/commands.sh"
    echo "--- $id ---"
    if "${cmd[@]}" > "$out/$id.log" 2>&1; then
        echo "passed $id"
    else
        tail -40 "$out/$id.log"
        failed=1
    fi
}
for mode in wake remote local; do
    for reader in normal stalled; do
        for clients in 1 4; do
            probe "$mode-t16-w256k-$reader-c$clients" --mode "$mode" --turns 16 --width 262144 \
                --reader "$reader" --clients "$clients"
        done
    done
    probe "$mode-t16-w64k-normal-c1" --mode "$mode" --turns 16 --width 65536
    probe "$mode-t64-w256k-normal-c1" --mode "$mode" --turns 64 --width 262144
 done
probe idle-t16-w256k-normal-c1 --mode idle --turns 16 --width 262144
for reader in normal stalled; do
    for clients in 1 4; do
        for mode in remote local; do
            probe "$mode-reconnect-complete-$reader-c$clients" --mode "$mode" --reconnect --refresh complete --reader "$reader" --clients "$clients"
        done
        probe "remote-compact-$reader-c$clients" --mode remote --refresh compact --reader "$reader" --clients "$clients"
        probe "local-worker-compact-$reader-c$clients" --mode local --refresh worker-compact --reader "$reader" --clients "$clients"
    done
 done
exit "$failed"
