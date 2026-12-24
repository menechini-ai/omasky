#!/bin/sh
# Fake `omasky` for the QML harness. State lives in $FAKE_DIR:
#   down      while this file exists, `events` exits 1 (daemon stopped)
#   argv.log  one line per action received (toggle|listen|cancel|confirm|deny|overlay on|off)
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
    while [ ! -e "$dir/down" ]; do sleep 0.1; done
    echo "o daemon não está rodando" >&2
    exit 1
    ;;
  toggle|listen|cancel|confirm|deny)
    printf '%s\n' "$*" >> "$dir/argv.log"
    ;;
  overlay)
    if [ "$*" = "overlay on" ] || [ "$*" = "overlay off" ]; then
      printf '%s\n' "$*" >> "$dir/argv.log"
    else
      echo "unexpected: $*" >&2
      exit 2
    fi
    ;;
  discover)
    if [ "$*" = "discover shortcuts Omasky --json" ]; then
      printf '[{"action":"toggle","keys":"SUPER SHIFT + V"}]\n'
    else
      echo "unexpected: $*" >&2
      exit 2
    fi
    ;;
  *)
    echo "unexpected: $*" >&2
    exit 2
    ;;
esac
