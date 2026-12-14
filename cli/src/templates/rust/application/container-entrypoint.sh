#!/bin/sh
set -eu

bindir=$1
shift
# Compose and deployments can select a service or worker and pass its arguments.
if [ "$#" -gt 0 ]; then
    case "$1" in
        -*) ;;
        *) exec "$@" ;;
    esac
fi

# A direct image launch has no process override. Only infer an unambiguous binary.
default=
for binary in "$bindir"/*; do
    [ -f "$binary" ] && [ -x "$binary" ] || continue
    if [ -n "$default" ]; then
        echo "Multiple Rust binaries in $bindir; specify the service or worker command." >&2
        exit 64
    fi
    default=$binary
done
if [ -z "$default" ]; then
    echo "No runnable Rust binary in $bindir." >&2
    exit 64
fi
exec "$default" "$@"
