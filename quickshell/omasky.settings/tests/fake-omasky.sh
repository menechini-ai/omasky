#!/bin/sh
# Fake `omasky` for the settings widget: plays fixed JSON, records fixed-argv
# calls and reads a key only from stdin (never prints or logs it).
dir="$FAKE_DIR"
cmd="$1"
shift
case "$cmd" in
  status)
    if [ -e "$dir/down" ]; then exit 1; fi
    echo "Idle"; exit 0 ;;
  events)
    if [ -e "$dir/down" ]; then exit 1; fi
    exec /usr/bin/sleep 30 ;;
  settings)
    case "$1" in
      get)
        /usr/bin/cat "$FAKE_SETTINGS"; exit 0 ;;
      set-key)
        id="$2"
        IFS= read -r secret || secret=""
        printf 'stdin-len=%s\n' "${#secret}" > "$dir/key.stdin"
        printf 'settings set-key %s\n' "$id" >> "$dir/argv.log"
        exit 0 ;;
      set)
        shift
        printf 'settings set %s\n' "$*" >> "$dir/argv.log"
        exit 0 ;;
    esac ;;
  providers)
    if [ "$1" = "catalog" ]; then
      /usr/bin/cat "$FAKE_CATALOG"; exit 0
    fi ;;
  reload)
    printf 'reload\n' >> "$dir/argv.log"; exit 0 ;;
esac
exit 2
