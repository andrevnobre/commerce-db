#!/usr/bin/env bash
# The side-by-side demo (#127), with one command:
#
#   apps/demo-store/side-by-side.sh [tuned|median]
#
# 1. starts the typical stack afresh (stack/run.sh: Postgres, Redis,
#    Elasticsearch, Kafka, Debezium, the sync worker) — any data it held is
#    deleted;
# 2. writes the demo store's clothes catalog as a catalog file and loads it
#    into the stack and into a new commerce-db, stored in a temporary
#    directory, on 127.0.0.1:$ENGINE_PORT (50052 by default, so as not to
#    meet a server of your own on 50051);
# 3. checks that the two answer alike on every surface (`compare agree`);
# 4. serves the stack's backend over HTTP (`stack serve`) with the policy
#    asked for, tuned by default;
# 5. runs the demo store: open http://localhost:3000/side-by-side.
#
# Ctrl-C stops the engine, the backend and the store; the stack's
# containers stay up until `stack/run.sh down`. Needs Docker, Rust, Node
# 22+ and curl. `npm run record` (in apps/demo-store, while this runs)
# records docs/images/side-by-side.gif.

set -euo pipefail
policy=${1:-tuned}
case "$policy" in tuned | median) ;; *)
  sed -n '2,20p' "$0"
  exit 1
  ;;
esac
root=$(cd "$(dirname "$0")/../.." && pwd)
demo=$root/apps/demo-store
port=${ENGINE_PORT:-50052}
tenant=lado-a-lado
work=$(mktemp -d -t side-by-side.XXXXXX)
pids=()
cleanup() {
  for pid in ${pids[@]+"${pids[@]}"}; do kill "$pid" 2> /dev/null || true; done
  wait 2> /dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

echo "== building commerce-db, compare and stack"
(cd "$root" && cargo build --release -q -p server -p compare -p stack)
bin=$root/target/release

echo "== writing the catalog file"
[ -d "$demo/node_modules" ] || npm --prefix "$demo" install
npm --prefix "$demo" run --silent catalog-file > "$work/catalog.jsonl"
echo "$(grep -c '"kind":"product"' "$work/catalog.jsonl") products"

echo "== starting the typical stack afresh"
"$root/stack/run.sh" down > /dev/null 2>&1 || true
"$root/stack/run.sh" up
"$root/stack/run.sh" load "$work/catalog.jsonl"

echo "== starting commerce-db on 127.0.0.1:$port"
COMMERCEDB_TOKEN=$(openssl rand -hex 32)
export COMMERCEDB_TOKEN
"$bin/commerce-db" --listen "127.0.0.1:$port" --dir "$work/engine" 2> "$work/engine.log" &
pids+=($!)
for _ in $(seq 1 50); do
  if (: > "/dev/tcp/127.0.0.1/$port") 2> /dev/null; then break; fi
  sleep 0.1
done
"$bin/compare" load-engine --endpoint "http://127.0.0.1:$port" --tenant "$tenant" "$work/catalog.jsonl"

echo "== do both answer alike?"
"$bin/compare" agree --endpoint "http://127.0.0.1:$port" --tenant "$tenant" --policy "$policy" "$work/catalog.jsonl"

echo "== serving the stack's backend ($policy) on 127.0.0.1:8090"
"$bin/stack" serve --policy "$policy" &
pids+=($!)

echo "== the demo store: http://localhost:3000/side-by-side"
cd "$demo"
COMMERCEDB_ADDR=127.0.0.1:$port SIDE_BY_SIDE_TENANT=$tenant STACK_URL=http://127.0.0.1:8090 npm run dev
