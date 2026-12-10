#!/usr/bin/env bash
# Before/after for #139 on the Mac: BEFORE_BIN_DIR AFTER_BIN_DIR OUT_DIR
# Three runs each: every surface warm, pages/listings/related cold, and
# price changes, on the benchmark catalog (stack/run.sh export), which
# must be bench.jsonl next to this script. Uses ./data for the engine.
set -u
BEFORE=$1; AFTER=$2; OUT=$3
S=$(cd "$(dirname "$0")" && pwd); mkdir -p $OUT
export COMMERCEDB_TOKEN=bench-admin-token-0123456789abcdef
EP=http://127.0.0.1:50051
one() { # BIN SIDE RUN
  local BIN=$1 SIDE=$2 R=$3; mkdir -p $OUT/$SIDE
  pkill -f "commerce-db --listen 127.0.0.1:50051"; sleep 1; rm -rf $S/data
  ($BIN/commerce-db --listen 127.0.0.1:50051 --dir $S/data --allow-plaintext > $S/server.log 2>&1 &); sleep 2
  $BIN/compare load-engine --endpoint $EP --tenant b --max-answers 100000 --max-answer-mib 512 $S/bench.jsonl > /dev/null
  $BIN/compare speed --target engine --endpoint $EP --tenant b --mode warm --clients 1,4,16,64,256 --seconds 10 --json $S/bench.jsonl > $OUT/$SIDE/engine-warm-$R.json 2>> $OUT/log.txt || echo "$SIDE warm $R failed" >> $OUT/log.txt
  $BIN/compare speed --target engine --endpoint $EP --tenant b --mode cold --ops page,listing,related --clients 1,4,16,64,256 --seconds 10 --json \
    --reset "pkill -f 'commerce-db --listen 127.0.0.1:50051'; sleep 1; ($BIN/commerce-db --listen 127.0.0.1:50051 --dir $S/data --allow-plaintext >> $S/server.log 2>&1 &); sleep 2" \
    $S/bench.jsonl > $OUT/$SIDE/engine-cold-$R.json 2>> $OUT/log.txt || echo "$SIDE cold $R failed" >> $OUT/log.txt
  $BIN/compare speed --target engine --endpoint $EP --tenant b --ops write --clients 1,4,16,64,256 --seconds 10 --json $S/bench.jsonl > $OUT/$SIDE/engine-write-$R.json 2>> $OUT/log.txt || echo "$SIDE write $R failed" >> $OUT/log.txt
}
for r in 1 2 3; do
  one $BEFORE before $r
  one $AFTER after $r
done
pkill -f "commerce-db --listen 127.0.0.1:50051"
echo finished >> $OUT/log.txt
