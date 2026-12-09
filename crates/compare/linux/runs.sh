#!/usr/bin/env bash
# The comparison benchmark's published runs, on one Linux machine, with
# both systems in containers: write to visible (#121), when things break
# (#122), read speed and write cost (#123), what there is to run (#125).
# Search quality (#124) does not depend on the machine and is not here.
#
#   crates/compare/linux/runs.sh            (from a built checkout; setup.sh)
#
# The systems' containers get the cores in SYSTEM_CPUS, the benchmark's
# clients (and the stack's backend, which runs in their process) the
# cores in CLIENT_CPUS, so neither takes the other's.
#
#   OUT=results  RUNS=3  ONLY=visible,failures,speed,resources
#   SYSTEM_CPUS=0-7  CLIENT_CPUS=8-15
#
# Every run starts on a freshly started, freshly loaded system. A run
# that fails is logged in $OUT/runs.log and the rest go on.

set -uo pipefail
cd "$(dirname "$0")/../../.."

OUT=$(mkdir -p "${OUT:-results}" && cd "${OUT:-results}" && pwd)
RUNS=${RUNS:-3}
ONLY=${ONLY:-visible,failures,speed,resources}
SYSTEM_CPUS=${SYSTEM_CPUS:-0-7}
CLIENT_CPUS=${CLIENT_CPUS:-8-15}
export COMMERCEDB_TOKEN=${COMMERCEDB_TOKEN:-bench-admin-token-0123456789abcdef}

COMPARE="taskset -c $CLIENT_CPUS ./target/release/compare"
ENGINE=commerce-engine-engine-1
S=commerce-stack
WORK=$(mktemp -d)
PROBE_CATALOG=$WORK/probe.jsonl
BENCH_CATALOG=$WORK/bench.jsonl

log() { echo "$(date -u +%FT%TZ) $*" | tee -a "$OUT/runs.log" >&2; }
wanted() { [[ ",$ONLY," == *",$1,"* ]]; }

# Fixes every running container to the systems' cores.
pin() {
  local ids
  ids=$(docker ps -q)
  [ -z "$ids" ] || docker update --cpuset-cpus "$SYSTEM_CPUS" $ids > /dev/null
}

down_all() {
  (cd stack && ./run.sh down > /dev/null 2>&1)
  docker compose down -v > /dev/null 2>&1
}

# The engine, started empty, then loaded with CATALOG [load-engine flags].
engine_up() {
  down_all
  docker compose up -d > /dev/null 2>&1 || return 1
  pin
  sleep 5
}
engine_loaded() {
  local catalog=$1; shift
  engine_up && $COMPARE load-engine "$@" "$catalog" > /dev/null
}

stack_up() {
  down_all
  (cd stack && ./run.sh up > /dev/null 2>&1) || return 1
  pin
}
stack_loaded() {
  stack_up && (cd stack && ./run.sh load "$1" > /dev/null 2>&1) && pin
}

# go NAME FILE COMMAND...: runs COMMAND, its output into FILE.
go() {
  local name=$1 file=$2; shift 2
  log "start $name"
  if "$@" > "$file" 2> "$WORK/$name.err"; then
    log "done $name"
  else
    log "FAILED $name: $(tail -3 "$WORK/$name.err" | tr '\n' ' ')"
  fi
}

sync_log() { # FILE: the sync worker's lag lines
  (cd stack && docker compose logs -t sync 2>/dev/null \
    | grep -E 'behind|following' | sed 's/^sync-1  | //') > "$1"
}

machine() {
  {
    echo "commit ${COMMIT:-$(git rev-parse HEAD)}"
    echo "date $(date -u +%FT%TZ)"
    if command -v ec2metadata > /dev/null; then
      echo "instance $(ec2metadata --instance-type) $(ec2metadata --availability-zone)"
    fi
    echo "kernel $(uname -r)"
    echo "systems on cores $SYSTEM_CPUS, clients on cores $CLIENT_CPUS"
    echo
    lscpu | grep -E '^(Architecture|CPU\(s\)|Model name|Thread|Core|Socket|NUMA node\(s\))'
    free -g | head -2
    echo
    df -hT /var/lib/docker | tail -1
    lsblk -d -o NAME,MODEL,SIZE,ROTA | grep -v loop
    echo
    docker version --format 'docker {{.Server.Version}}'
    docker compose version
  } > "$OUT/machine.txt" 2>&1
}

# --- the catalogs -------------------------------------------------------

./target/release/compare export > "$PROBE_CATALOG"
(cd stack && ./run.sh up > /dev/null 2>&1 && ./run.sh export > "$BENCH_CATALOG") \
  || { log "could not export the benchmark catalog"; exit 1; }
machine
log "catalogs ready; runs: $ONLY, $RUNS each"

# --- #121 write to visible ----------------------------------------------

visible() {
  local out=$OUT/visible
  mkdir -p "$out"
  engine_probe() { # NAME FLAGS...
    local name=$1; shift
    engine_loaded "$PROBE_CATALOG" --tenant t || { log "FAILED loading $name"; return; }
    go "$name" "$out/$name.json" $COMPARE probe --target engine --tenant t "$@" --json
  }
  stack_probe() { # NAME FLAGS...
    local name=$1; shift
    stack_loaded "$PROBE_CATALOG" || { log "FAILED loading $name"; return; }
    go "$name" "$out/$name.json" $COMPARE probe --target stack "$@" --json
    sync_log "$out/$name.pipeline.txt"
  }
  for run in $(seq 1 "$RUNS"); do
    engine_probe "engine-$run"
    stack_probe "tuned-$run" --policy tuned
    stack_probe "median-$run" --policy median
  done
  stack_probe median-ttl60 --policy median --ttl 60
  stack_probe median-ttl30 --policy median --ttl 30
  for run in $(seq 1 "$RUNS"); do
    engine_probe "peak-engine-$run" --rate 500 --writes 30000 --writers 8
    stack_probe "peak-tuned-$run" --policy tuned --rate 500 --writes 30000 --writers 8
  done
}

# --- #122 when things break ---------------------------------------------

failures() {
  local out=$OUT/failures
  mkdir -p "$out"
  local common=(--writes 6000 --fault-at 30 --json)
  for run in $(seq 1 "$RUNS"); do
    local name=engine-restart-$run
    if engine_loaded "$PROBE_CATALOG" --tenant t; then
      go "$name" "$out/$name.json" $COMPARE probe --target engine --tenant t "${common[@]}" \
        --kill "docker kill $ENGINE > /dev/null" --start "docker start $ENGINE > /dev/null"
      docker logs "$ENGINE" > "$out/$name.server.txt" 2>&1
    else
      log "FAILED loading $name"
    fi
    for fault in "tuned-worker sync --policy tuned --fault-for 30" \
                 "tuned-redis redis --policy tuned" \
                 "median-redis redis --policy median" \
                 "tuned-postgres postgres --policy tuned"; do
      set -- $fault
      name=$1-$run
      local part=$S-$2-1
      shift 2
      stack_loaded "$PROBE_CATALOG" || { log "FAILED loading $name"; continue; }
      go "$name" "$out/$name.json" $COMPARE probe --target stack "${common[@]}" "$@" \
        --kill "docker kill $part > /dev/null" --start "docker start $part > /dev/null"
      sync_log "$out/$name.pipeline.txt"
      (cd stack && docker compose logs -t connect 2>/dev/null \
        | grep -E 'restart|Restart|retriable' | sed 's/^connect-1  | //') > "$out/$name.connect.txt"
    done
  done
}

# --- #123 read speed and write cost -------------------------------------

speed() {
  local out=$OUT/speed
  mkdir -p "$out"
  local s=(speed --clients 1,4,16,64,256 --seconds 10 --json)
  local restart="docker kill $ENGINE > /dev/null; docker start $ENGINE > /dev/null"
  local flush="docker exec $S-redis-1 redis-cli FLUSHALL > /dev/null"
  down_all
  go null "$out/null.json" $COMPARE "${s[@]}" --target null --ops page,write "$BENCH_CATALOG"
  for run in $(seq 1 "$RUNS"); do
    if engine_loaded "$BENCH_CATALOG" --tenant b --max-answers 100000 --max-answer-mib 512; then
      go "engine-warm-$run" "$out/engine-warm-$run.json" \
        $COMPARE "${s[@]}" --target engine --tenant b --mode warm "$BENCH_CATALOG"
      go "engine-cold-$run" "$out/engine-cold-$run.json" \
        $COMPARE "${s[@]}" --target engine --tenant b --mode cold --ops page,listing,related \
        --reset "$restart" "$BENCH_CATALOG"
      go "engine-write-$run" "$out/engine-write-$run.json" \
        $COMPARE "${s[@]}" --target engine --tenant b --ops write "$BENCH_CATALOG"
    else
      log "FAILED loading engine-$run"
    fi
    if stack_loaded "$BENCH_CATALOG"; then
      go "tuned-warm-$run" "$out/tuned-warm-$run.json" \
        $COMPARE "${s[@]}" --target stack --policy tuned --mode warm "$BENCH_CATALOG"
      go "tuned-cold-$run" "$out/tuned-cold-$run.json" \
        $COMPARE "${s[@]}" --target stack --policy tuned --mode cold --ops page,listing,related \
        --reset "$flush" "$BENCH_CATALOG"
      go "tuned-write-$run" "$out/tuned-write-$run.json" \
        $COMPARE "${s[@]}" --target stack --policy tuned --ops write "$BENCH_CATALOG"
      go "median-write-$run" "$out/median-write-$run.json" \
        $COMPARE "${s[@]}" --target stack --policy median --ops write "$BENCH_CATALOG"
    else
      log "FAILED loading stack-$run"
    fi
  done
}

# --- #125 what there is to run ------------------------------------------

resources() {
  local out=$OUT/resources
  mkdir -p "$out"
  local engine="$ENGINE:/data"
  local up="$S-postgres-1:/var/lib/postgresql,$S-redis-1,$S-elasticsearch-1:/usr/share/elasticsearch/data,$S-kafka-1:/var/lib/kafka/data,$S-connect-1"
  local all="$up,$S-sync-1"
  measure() { # NAME LABEL PARTS FLAGS...
    local name=$1 label=$2 parts=$3; shift 3
    go "$name" "$out/$name.json" $COMPARE resources --json --label "$label" --parts "$parts" "$@"
  }
  under_load() { # NAME PROBE-FLAGS...: the probe, its own CPU timed
    local name=$1; shift
    echo "/usr/bin/time -f '%e real %U user %S sys' $COMPARE probe $* --json" \
         "> $out/$name.probe.json 2> $out/$name.client.txt"
  }
  for run in $(seq 1 "$RUNS"); do
    if engine_up; then
      sleep 25
      measure "engine-empty-$run" "engine, empty" "$engine" --seconds 30
      $COMPARE load-engine --tenant t "$PROBE_CATALOG" > /dev/null
      sleep 30
      measure "engine-loaded-$run" "engine, loaded" "$engine" --seconds 30
      measure "engine-load-$run" "engine, under load" "$engine" \
        --run "$(under_load "engine-load-$run" --target engine --tenant t)"
    else
      log "FAILED starting engine-$run"
    fi
    if stack_up; then
      sleep 30
      measure "stack-empty-$run" "stack, empty" "$up" --seconds 30
      (cd stack && ./run.sh load "$PROBE_CATALOG" > /dev/null 2>&1) && pin
      sleep 30
      measure "stack-loaded-$run" "stack, loaded" "$all" --seconds 30
      measure "stack-load-$run" "stack, under load" "$all" \
        --run "$(under_load "stack-load-$run" --target stack --policy tuned)"
    else
      log "FAILED starting stack-$run"
    fi
  done
  down_all
  docker image ls --format '{{.Repository}}:{{.Tag}} {{.Size}}' \
    | grep -v -E '/(rust|debian):' \
    > "$out/images.txt"
}

for part in visible failures speed resources; do
  if wanted "$part"; then
    log "== $part"
    "$part"
  fi
done
down_all
log "all done"
touch "$OUT/DONE"
