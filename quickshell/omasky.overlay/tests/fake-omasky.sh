#!/bin/sh
# Fake `omasky` for the overlay harness. State lives in $FAKE_DIR:
#   down      while this file exists, `events` exits 1 (daemon stopped)
# $FAKE_FIXTURE is the events.jsonl that `events` plays.
dir=${FAKE_DIR:?FAKE_DIR is required}
case "$1" in
  events)
    if [ -e "$dir/down" ]; then
      echo "o daemon não está rodando" >&2
      exit 1
    fi
    while IFS= read -r line; do
      printf '%s\n' "$line"
      sleep 0.02
    done < "${FAKE_FIXTURE:?FAKE_FIXTURE is required}"
    # Stay connected until the daemon "stops" or the harness kills us.
    while [ ! -e "$dir/down" ]; do sleep 0.05; done
    echo "o daemon não está rodando" >&2
    exit 1
    ;;
  *)
    echo "unexpected: $*" >&2
    exit 2
    ;;
esac
