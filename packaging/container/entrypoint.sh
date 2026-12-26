#!/bin/sh
# What the container runs. Arguments go to `cordial --play` unchanged, so
# `--place-id N` joins a game and `--set KEY=VALUE` changes a setting.
set -eu

XDG_RUNTIME_DIR=$(mktemp -d /tmp/cordial-runtime.XXXXXX)
export XDG_RUNTIME_DIR

# Every start, because Roblox refuses builds that have fallen behind. A failure
# is not fatal: the build already in the volume may still be accepted, and with
# none `--play` exits 4 and says so.
cordial --update-roblox || echo "cordial-container: no update, trying the build already here" >&2

# The game is told to stop, not the compositor. cage 0.1.5 aborts on SIGTERM and
# takes the game down with it before it has saved anything. Set after the
# download, which a plain SIGTERM may end.
stop() {
    # shellcheck disable=SC2046 # one word per pid
    kill -TERM $(pidof cordial-run || pidof cordial) 2>/dev/null || true
}
trap stop TERM INT

if [ "${CORDIAL_VNC:-0}" = 1 ]; then
    echo "cordial-container: VNC on port 5900 with no password; publish it to 127.0.0.1 only" >&2
    # Ended with the game, or cage waits for it and the container never exits.
    set -- sh -c 'wayvnc 0.0.0.0 5900 & cordial --play "$@"; status=$?; kill $!; exit $status' sh "$@"
else
    set -- cordial --play "$@"
fi
WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 cage -- "$@" &
cage=$!

# A trapped signal ends `wait` early, so ask again until cage itself is gone.
status=0
wait "$cage" || status=$?
while kill -0 "$cage" 2>/dev/null; do
    status=0
    wait "$cage" || status=$?
done
exit "$status"
