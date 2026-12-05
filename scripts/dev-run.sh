#!/bin/sh
# Rebuild Rustify.app and restart it with logging (macOS, for development).
#
#   scripts/dev-run.sh            debug build (fast incremental rebuilds)
#   scripts/dev-run.sh --release  optimised build (slow, full LTO)
#
# Only the .app is built; the .dmg that a plain `cargo bundle` also makes is
# skipped, which is what made rebuilds slow. The log goes to
# target/rustify-dev.log (override with RUSTIFY_DEV_LOG); RUSTIFY_LOG sets the
# log filter as usual.
set -eu

cd "$(dirname "$0")/.."
root=$(pwd)

profile=debug
for arg in "$@"; do
    [ "$arg" = "--release" ] && profile=release
done

(cd rustify-gui && cargo bundle --format osx "$@")

app="$root/target/$profile/bundle/osx/Rustify.app"
exe="$app/Contents/MacOS/rustify"
# Matches this checkout's app whether it was started by absolute path or from
# the repository root by relative path.
running="^($root/)?target/$profile/bundle/osx/Rustify\\.app/Contents/MacOS/rustify"
log=${RUSTIFY_DEV_LOG:-$root/target/rustify-dev.log}

# Quit a Rustify started from this checkout (its web player helper exits
# with it), waiting at most 5 s before forcing it.
if pkill -f "$running" 2>/dev/null; then
    i=0
    while pgrep -f "$running" >/dev/null 2>&1; do
        i=$((i + 1))
        if [ "$i" -ge 10 ]; then
            pkill -9 -f "$running" 2>/dev/null || true
            break
        fi
        sleep 0.5
    done
fi

RUSTIFY_LOG=${RUSTIFY_LOG:-info} nohup "$exe" >"$log" 2>&1 &
echo "Rustify ($profile) restarted, pid $!. Log: $log"
echo "Follow it with: tail -f \"$log\""
