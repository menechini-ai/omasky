#!/bin/sh
# Fake `hyprctl` for the overlay harness. Records every argv in
# $FAKE_DIR/hypr.log and answers only the three read-only geometry queries.
# The JSON is invented and carries no real window title, class or address.
dir=${FAKE_DIR:?FAKE_DIR is required}
printf '%s\n' "$*" >> "$dir/hypr.log"
case "$*" in
  "-j monitors")
    cat <<'EOF'
[{"id":0,"x":0,"y":0,"width":1920,"height":1080,"scale":1,"transform":0,"focused":true,"activeWorkspace":{"id":2,"name":"dois"},"name":"HDMI-A-1"},{"id":1,"x":1920,"y":0,"width":1920,"height":1080,"scale":1,"transform":0,"focused":false,"activeWorkspace":{"id":3,"name":"tres"},"name":"DP-1"}]
EOF
    ;;
  "-j activewindow")
    cat <<'EOF'
{"at":[300,200],"size":[400,300],"monitor":0,"workspace":{"id":2,"name":"dois"},"focusHistoryID":1,"mapped":true,"hidden":false,"class":"app-ficticio","title":"titulo-ficticio","pid":4242,"address":"0xdeadbeef"}
EOF
    ;;
  "-j clients")
    cat <<'EOF'
[{"at":[100,100],"size":[800,600],"monitor":0,"workspace":{"id":2,"name":"dois"},"focusHistoryID":5,"mapped":true,"hidden":false,"class":"app-ficticio","title":"titulo-ficticio","pid":4242,"address":"0xdeadbeef"},{"at":[400,200],"size":[600,400],"monitor":0,"workspace":{"id":2,"name":"dois"},"focusHistoryID":2,"mapped":true,"hidden":false,"class":"app-ficticio","title":"outro-ficticio","pid":4243,"address":"0xfeedface"},{"at":[2000,100],"size":[800,600],"monitor":1,"workspace":{"id":3,"name":"tres"},"focusHistoryID":1,"mapped":true,"hidden":false,"class":"app-ficticio","title":"titulo-ficticio","pid":4244,"address":"0x1234abcd"}]
EOF
    ;;
  *)
    echo "unexpected: $*" >&2
    exit 2
    ;;
esac
