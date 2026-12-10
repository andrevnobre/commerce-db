#!/usr/bin/env bash
# The comparison benchmark's published runs, on one Linux machine, with
# both systems in containers: write to visible (#121), when things break
# (#122), read speed and write cost (#123), what there is to run (#125).
# Search quality (#124) does not depend on the machine and is not here.
#
#   crates/compare/linux/runs.sh            (from a built checkout; setup.sh)
#   crates/compare/linux/runs.sh visible/tuned-2 speed/engine-1
#                                           (only those runs, again)
#
# The systems' containers get the cores in SYSTEM_CPUS, the benchmark's
# clients (and the stack's backend, which runs in their process) the
# cores in CLIENT_CPUS, so neither takes the other's.
#
#   OUT=results  RUNS=3  ONLY=visible,failures,speed,resources
#   SYSTEM_CPUS=0-7  CLIENT_CPUS=8-15
#
# Every run starts on a freshly started, freshly loaded system. Starting
# or loading is tried twice. A run that fails is logged in $OUT/runs.log,
# the rest go on, and the log ends with the command that runs the failed
# ones again.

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

# Starting and loading write into $WORK/start.txt; a failure is tried
# once more, and logged with the end of that output.
twice() { # WHAT COMMAND...
  local what=$1 attempt; shift
  for attempt in 1 2; do
    "$@" && return 0
    log "$what failed (attempt $attempt): $(tail -3 "$WORK/start.txt" | tr '\n' ' ')"
  done
  return 1
}

# The engine, started empty, then loaded with CATALOG [load-engine flags].
engine_up_once() {
  down_all
  docker compose up -d > "$WORK/start.txt" 2>&1 || return 1
  pin
  sleep 5
}
engine_up() { twice "starting the engine" engine_up_once; }
engine_loaded_once() {
  local catalog=$1; shift
  engine_up_once && $COMPARE load-engine "$@" "$catalog" >> "$WORK/start.txt" 2>&1
}
engine_loaded() { twice "loading the engine" engine_loaded_once "$@"; }

stack_up_once() {
  down_all
  (cd stack && ./run.sh up > "$WORK/start.txt" 2>&1) || return 1
  pin
}
stack_up() { twice "starting the stack" stack_up_once; }
stack_loaded_once() {
  stack_up_once && (cd stack && ./run.sh load "$1" >> "$WORK/start.txt" 2>&1) && pin
}
stack_loaded() { twice "loading the stack" stack_loaded_once "$1"; }

# go NAME FILE COMMAND...: runs COMMAND, its output into FILE.
go() {
  local name=$1 file=$2; shift 2
  log "start $name"
  if "$@" > "$file" 2> "$WORK/$name.err"; then
    log "done $name"
  else
    log "FAILED $name: $(tail -3 "$WORK/$name.err" | tr '\n' ' ')"
    UNIT_FAILED=1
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

# --- #121 write to visible ----------------------------------------------

PEAK=(--rate 500 --writes 30000 --writers 8)

probe_engine() { # OUT NAME FLAGS...
  local out=$1 name=$2; shift 2
  engine_loaded "$PROBE_CATALOG" --tenant t || return 1
  go "$name" "$out/$name.json" $COMPARE probe --target engine --tenant t "$@" --json
}
probe_stack() { # OUT NAME FLAGS...
  local out=$1 name=$2; shift 2
  stack_loaded "$PROBE_CATALOG" || return 1
  go "$name" "$out/$name.json" $COMPARE probe --target stack "$@" --json
  sync_log "$out/$name.pipeline.txt"
}

# --- #122 when things break ---------------------------------------------

FAULT=(--writes 6000 --fault-at 30)

fault_engine() { # OUT NAME
  local out=$1 name=$2
  engine_loaded "$PROBE_CATALOG" --tenant t || return 1
  go "$name" "$out/$name.json" $COMPARE probe --target engine --tenant t "${FAULT[@]}" --json \
    --kill "docker kill $ENGINE > /dev/null" --start "docker start $ENGINE > /dev/null"
  docker logs "$ENGINE" > "$out/$name.server.txt" 2>&1
}
fault_stack() { # OUT NAME PART FLAGS...
  local out=$1 name=$2 part=$S-$3-1; shift 3
  stack_loaded "$PROBE_CATALOG" || return 1
  go "$name" "$out/$name.json" $COMPARE probe --target stack "${FAULT[@]}" "$@" --json \
    --kill "docker kill $part > /dev/null" --start "docker start $part > /dev/null"
  sync_log "$out/$name.pipeline.txt"
  (cd stack && docker compose logs -t connect 2>/dev/null \
    | grep -E 'restart|Restart|retriable' | sed 's/^connect-1  | //') > "$out/$name.connect.txt"
}

# --- #123 read speed and write cost -------------------------------------

SPEED=(speed --clients 1,4,16,64,256 --seconds 10 --json)

speed_null() { # OUT
  down_all
  go null "$1/null.json" $COMPARE "${SPEED[@]}" --target null --ops page,write "$BENCH_CATALOG"
}
speed_engine() { # OUT RUN
  local out=$1 run=$2 s=("${SPEED[@]}" --target engine --tenant b)
  engine_loaded "$BENCH_CATALOG" --tenant b --max-answers 100000 --max-answer-mib 512 || return 1
  go "engine-warm-$run" "$out/engine-warm-$run.json" $COMPARE "${s[@]}" --mode warm "$BENCH_CATALOG"
  go "engine-cold-$run" "$out/engine-cold-$run.json" $COMPARE "${s[@]}" --mode cold \
    --ops page,listing,related --reset "docker kill $ENGINE > /dev/null; docker start $ENGINE > /dev/null" \
    "$BENCH_CATALOG"
  go "engine-write-$run" "$out/engine-write-$run.json" $COMPARE "${s[@]}" --ops write "$BENCH_CATALOG"
}
speed_stack() { # OUT RUN
  local out=$1 run=$2 s=("${SPEED[@]}" --target stack)
  stack_loaded "$BENCH_CATALOG" || return 1
  go "tuned-warm-$run" "$out/tuned-warm-$run.json" $COMPARE "${s[@]}" --policy tuned --mode warm "$BENCH_CATALOG"
  go "tuned-cold-$run" "$out/tuned-cold-$run.json" $COMPARE "${s[@]}" --policy tuned --mode cold \
    --ops page,listing,related --reset "docker exec $S-redis-1 redis-cli FLUSHALL > /dev/null" \
    "$BENCH_CATALOG"
  go "tuned-write-$run" "$out/tuned-write-$run.json" $COMPARE "${s[@]}" --policy tuned --ops write "$BENCH_CATALOG"
  go "median-write-$run" "$out/median-write-$run.json" $COMPARE "${s[@]}" --policy median --ops write "$BENCH_CATALOG"
}

# --- #125 what there is to run ------------------------------------------

STACK_PARTS="$S-postgres-1:/var/lib/postgresql,$S-redis-1,$S-elasticsearch-1:/usr/share/elasticsearch/data,$S-kafka-1:/var/lib/kafka/data,$S-connect-1"

measure() { # OUT NAME LABEL PARTS FLAGS...
  local out=$1 name=$2 label=$3 parts=$4; shift 4
  go "$name" "$out/$name.json" $COMPARE resources --json --label "$label" --parts "$parts" "$@"
}
under_load() { # OUT NAME PROBE-FLAGS...: the probe as a command, its own CPU timed
  local out=$1 name=$2; shift 2
  echo "/usr/bin/time -f '%e real %U user %S sys' $COMPARE probe $* --json" \
       "> $out/$name.probe.json 2> $out/$name.client.txt"
}
resources_engine() { # OUT RUN
  local out=$1 run=$2
  engine_up || return 1
  sleep 25
  measure "$out" "engine-empty-$run" "engine, empty" "$ENGINE:/data" --seconds 30
  $COMPARE load-engine --tenant t "$PROBE_CATALOG" > /dev/null || return 1
  sleep 30
  measure "$out" "engine-loaded-$run" "engine, loaded" "$ENGINE:/data" --seconds 30
  measure "$out" "engine-load-$run" "engine, under load" "$ENGINE:/data" \
    --run "$(under_load "$out" "engine-load-$run" --target engine --tenant t)"
}
resources_stack() { # OUT RUN
  local out=$1 run=$2
  stack_up || return 1
  sleep 30
  measure "$out" "stack-empty-$run" "stack, empty" "$STACK_PARTS" --seconds 30
  (cd stack && ./run.sh load "$PROBE_CATALOG" > "$WORK/start.txt" 2>&1) && pin || return 1
  sleep 30
  measure "$out" "stack-loaded-$run" "stack, loaded" "$STACK_PARTS,$S-sync-1" --seconds 30
  measure "$out" "stack-load-$run" "stack, under load" "$STACK_PARTS,$S-sync-1" \
    --run "$(under_load "$out" "stack-load-$run" --target stack --policy tuned)"
}
resources_images() { # OUT
  docker image ls --format '{{.Repository}}:{{.Tag}} {{.Size}}' \
    | grep -v -E '/(rust|debian):' > "$1/images.txt"
}

# --- units of work --------------------------------------------------------

# unit SECTION/NAME: one run, on a freshly started system, such as
# visible/tuned-2 or speed/engine-1. False if its system did not start.
unit() {
  local out=$OUT/${1%%/*} name=${1#*/}
  mkdir -p "$out"
  case $1 in
    visible/engine-*)        probe_engine "$out" "$name" ;;
    visible/peak-engine-*)   probe_engine "$out" "$name" "${PEAK[@]}" ;;
    visible/tuned-*)         probe_stack "$out" "$name" --policy tuned ;;
    visible/peak-tuned-*)    probe_stack "$out" "$name" --policy tuned "${PEAK[@]}" ;;
    visible/median-ttl*)     probe_stack "$out" "$name" --policy median --ttl "${name#median-ttl}" ;;
    visible/median-*)        probe_stack "$out" "$name" --policy median ;;
    failures/engine-restart-*) fault_engine "$out" "$name" ;;
    failures/tuned-worker-*) fault_stack "$out" "$name" sync --policy tuned --fault-for 30 ;;
    failures/tuned-redis-*)  fault_stack "$out" "$name" redis --policy tuned ;;
    failures/median-redis-*) fault_stack "$out" "$name" redis --policy median ;;
    failures/tuned-postgres-*) fault_stack "$out" "$name" postgres --policy tuned ;;
    speed/null)              speed_null "$out" ;;
    speed/engine-*)          speed_engine "$out" "${name#engine-}" ;;
    speed/stack-*)           speed_stack "$out" "${name#stack-}" ;;
    resources/engine-*)      resources_engine "$out" "${name#engine-}" ;;
    resources/stack-*)       resources_stack "$out" "${name#stack-}" ;;
    resources/images)        resources_images "$out" ;;
    *) log "no such run: $1"; return 1 ;;
  esac
}

# Every unit of the sections in ONLY, RUNS times each.
all_units() {
  local r
  if wanted visible; then
    for r in $(seq 1 "$RUNS"); do echo "visible/engine-$r visible/tuned-$r visible/median-$r"; done
    echo visible/median-ttl60 visible/median-ttl30
    for r in $(seq 1 "$RUNS"); do echo "visible/peak-engine-$r visible/peak-tuned-$r"; done
  fi
  if wanted failures; then
    for r in $(seq 1 "$RUNS"); do
      echo "failures/engine-restart-$r failures/tuned-worker-$r failures/tuned-redis-$r"
      echo "failures/median-redis-$r failures/tuned-postgres-$r"
    done
  fi
  if wanted speed; then
    echo speed/null
    for r in $(seq 1 "$RUNS"); do echo "speed/engine-$r speed/stack-$r"; done
  fi
  if wanted resources; then
    for r in $(seq 1 "$RUNS"); do echo "resources/engine-$r resources/stack-$r"; done
    echo resources/images
  fi
}

# --- the runs -------------------------------------------------------------

if [ $# -gt 0 ]; then units=("$@"); else read -r -a units <<< "$(all_units | tr '\n' ' ')"; fi

./target/release/compare export > "$PROBE_CATALOG"
(cd stack && ./run.sh up > /dev/null 2>&1 && ./run.sh export > "$BENCH_CATALOG") \
  || { log "could not export the benchmark catalog"; exit 1; }
[ -f "$OUT/machine.txt" ] || machine
log "catalogs ready; ${#units[@]} runs"

again=() section=
for u in "${units[@]}"; do
  [ "${u%%/*}" = "$section" ] || { section=${u%%/*}; log "== $section"; }
  UNIT_FAILED=
  unit "$u" || { log "FAILED $u: its system did not start"; UNIT_FAILED=1; }
  [ -z "$UNIT_FAILED" ] || again+=("$u")
done
down_all
[ ${#again[@]} -eq 0 ] || log "to run again: crates/compare/linux/runs.sh ${again[*]}"
log "all done"
touch "$OUT/DONE"
