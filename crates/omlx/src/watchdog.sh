# Parent-death watchdog for `omlx serve`. Run as:
#   /bin/sh -c "$(this file)" NAME LOG GRACE_TICKS COMMAND [ARGS...]
#
# stdin is a pipe held open by Didactum and never written to. It reaches EOF when
# Didactum closes it or dies in any way, SIGKILL included, and the whole process
# group of COMMAND is then terminated. Prints COMMAND's pid (also its process
# group id) on stdout. Written for macOS /bin/sh (bash 3.2).
log=$1
ticks=$2
shift 2
trap ':' TERM INT HUP
exec 3<&0

reap_group() {
    kill -TERM -- "-$child" 2>/dev/null
    n=0
    while kill -0 -- "-$child" 2>/dev/null && [ "$n" -lt "$ticks" ]; do
        sleep 0.1
        n=$((n + 1))
    done
    kill -KILL -- "-$child" 2>/dev/null
}

# Job control only around this launch: it gives the command its own process group.
set -m
"$@" </dev/null >>"$log" 2>&1 3<&- &
child=$!
set +m

# `read` is a builtin, so this reader stays a single process while stdin is open.
# Reap the child group directly on EOF so an early close before `wait` never hangs.
( while IFS= read -r _ <&3; do :; done; reap_group; kill -TERM $$ 2>/dev/null ) &
reader=$!

echo "$child"
exec >/dev/null

# Returns when the command exits, or when a signal (from the reader) arrives.
wait "$child"
status=$?

# Either way, nothing in the command's group or the reader may survive.
kill -KILL "$reader" 2>/dev/null
reap_group
wait "$child" 2>/dev/null
exit "$status"
