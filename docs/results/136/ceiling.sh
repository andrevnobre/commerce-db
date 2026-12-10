#!/usr/bin/env bash
# Before/after for #136 on the Mac: BIN_DIR OUT_PREFIX
set -u
BIN=$1; OUT=$2; S=$(dirname "$0")
export COMMERCEDB_TOKEN=bench-admin-token-0123456789abcdef
EP=http://127.0.0.1:50051
up() { pkill -f "commerce-db --listen 127.0.0.1:50051"; sleep 1; rm -rf $S/data
  ($BIN/commerce-db --listen 127.0.0.1:50051 --dir $S/data --allow-plaintext > $S/server.log 2>&1 &); sleep 2; }
mkdir -p $OUT
for r in 1 2 3; do
  up; $BIN/compare load-engine --endpoint $EP --tenant b --max-answers 100000 --max-answer-mib 512 $S/probe.jsonl > /dev/null
  $BIN/compare speed --target engine --endpoint $EP --tenant b --ops write --clients 1,4,16,64,256 --seconds 10 --json $S/probe.jsonl > $OUT/engine-write-$r.json 2>> $OUT/log.txt || echo "speed $r failed" >> $OUT/log.txt
  up; $BIN/compare load-engine --endpoint $EP --tenant t $S/probe.jsonl > /dev/null
  $BIN/compare probe --target engine --endpoint $EP --tenant t --rate 500 --writes 30000 --writers 8 --json > $OUT/peak-engine-$r.json 2>> $OUT/log.txt || echo "peak $r failed" >> $OUT/log.txt
done
pkill -f "commerce-db --listen 127.0.0.1:50051"
echo finished >> $OUT/log.txt
