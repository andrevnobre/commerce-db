#!/usr/bin/env bash
# Runs the typical stack the comparison benchmark measures.
#
#   ./run.sh up                     start every container and register the
#                                   Debezium connector; wait until healthy
#   ./run.sh load [FILE]            load a catalog file into Postgres (by
#                                   default the benchmark catalog, exported
#                                   with the flags in $EXPORT), then wait
#                                   until Elasticsearch holds every product
#   ./run.sh export [FLAGS]         write the benchmark catalog to stdout
#   ./run.sh status                 containers, connector, documents
#   ./run.sh down                   stop and delete everything, data included
#
# Needs Docker with Compose v2, curl, and nothing else: the stack's own
# commands run in the sync worker's image.

set -euo pipefail
cd "$(dirname "$0")"

compose() { docker compose -f compose.yaml "$@"; }
stack() { compose run --rm -T --no-deps sync stack "$@"; }
connect=http://127.0.0.1:8083
elastic=http://127.0.0.1:9200

register() {
  echo "registering the Debezium connector"
  curl -fsS -X PUT -H 'content-type: application/json' \
    --data @debezium/postgres.json "$connect/connectors/stack-postgres/config" > /dev/null
  # Until Connect has created it, the connector's status is a 404: not
  # yet, rather than a failure.
  for _ in $(seq 1 60); do
    state=$(curl -fsS "$connect/connectors/stack-postgres/status" 2> /dev/null \
      | sed -n 's/.*"tasks":\[{"id":0,"state":"\([A-Z]*\)".*/\1/p' || true)
    if [ "$state" = RUNNING ]; then return 0; fi
    sleep 1
  done
  echo "the connector is not running:" >&2
  curl -fsS "$connect/connectors/stack-postgres/status" >&2
  return 1
}

case "${1:-}" in
  up)
    compose build sync
    compose up -d --wait postgres redis elasticsearch kafka connect
    ;;
  load)
    file=${2:-}
    if [ -z "$file" ]; then
      file=$(mktemp -t catalog.XXXXXX)
      # shellcheck disable=SC2086
      stack export ${EXPORT:-} > "$file"
    fi
    products=$(grep -c '"kind":"product"' "$file")
    stack load --postgres "host=postgres user=stack password=stack dbname=stack" < "$file"
    register
    compose up -d sync
    stack wait-indexed --elasticsearch http://elasticsearch:9200 --count "$products"
    ;;
  export)
    shift
    stack export "$@"
    ;;
  status)
    compose ps
    curl -fsS "$connect/connectors/stack-postgres/status" && echo || true
    curl -fsS "$elastic/products/_count" && echo || true
    ;;
  down)
    compose down -v
    ;;
  *)
    sed -n '2,13p' "$0"
    exit 1
    ;;
esac
