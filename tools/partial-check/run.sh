#!/usr/bin/env bash
# run.sh <first seed> <seeds per process> <steps> <processes>
cd "$(dirname "$0")" || exit 1; rm -f bad-*.png out-*.txt
for i in $(seq 0 $(($4 - 1))); do timeout "${LIMIT:-60}" ./target/debug/partial-check $(($1 + i * $2)) "$2" "$3" > "out-$i.txt" 2>&1 & done; wait
grep -h 'seed .* step' out-*.txt | head -${SHOW:-12}; grep -h -A1 'panicked' out-*.txt | head -8; grep -h '^sum' out-*.txt | awk '{b+=$2; f+=$3; p+=$4; r+=$5; l+=$6; d+=$7} END {printf "total: %d bad, %d frames, %d partial, %d late by a frame, %d with other list heights, %.1f%% repainted on average\n", b, f, p, l, d, (p ? 100*r/p : 0)}'
