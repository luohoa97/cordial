#!/usr/bin/env bash
# The shell's and `cordial-window`'s `#[ignore]`d GTK tests, which need a display and a process each.
#
# Ignored means nobody runs them: one had been failing since launches moved to
# the build store and nothing said so. test.yml runs this, and so can you:
#
#     tools/display-tests.sh --workspace --features cordial-shell/webview,...
#
# The arguments are cargo's, so that what an earlier `cargo test` built is what
# runs. Needs `weston` and `dbus-run-session`. Everything happens inside a
# headless compositor on its own session bus with its own HOME, so no window,
# profile or keyring of yours is involved.
set -euo pipefail

if [ -z "${CORDIAL_DISPLAY_TESTS_INNER:-}" ]; then
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    cargo test "$@" --no-run 2>&1 | tee "$work/build"
    # Set out here, not inside: what the bus starts on demand (an accessibility
    # bus, a keyring, portals) gets the bus's environment, and with the real
    # runtime directory it replaced the desktop's own accessibility socket.
    # And into a file, because such a helper can outlive the run holding a pipe.
    mkdir -m 700 "$work/run" "$work/home"
    # A CI container is root, and root gets a warning dialog before every launch.
    # 65534 is `nobody` everywhere this runs.
    user=()
    if [ "$(id -u)" = 0 ]; then
        chown -R 65534:65534 "$work"
        user=(setpriv --reuid=65534 --regid=65534 --clear-groups)
    fi
    status=0
    env -u DISPLAY CORDIAL_DISPLAY_TESTS_INNER="$work" XDG_RUNTIME_DIR="$work/run" HOME="$work/home" \
        XDG_DATA_HOME="$work/home/data" XDG_CONFIG_HOME="$work/home/config" \
        XDG_CACHE_HOME="$work/home/cache" XDG_STATE_HOME="$work/home/state" \
        "${user[@]}" dbus-run-session -- "$0" >"$work/log" 2>&1 </dev/null || status=$?
    cat "$work/log"
    exit "$status"
fi

work=$CORDIAL_DISPLAY_TESTS_INNER
export WAYLAND_DISPLAY=cordial-tests GDK_BACKEND=wayland GSK_RENDERER=cairo GTK_A11Y=none
# Its own 1024x640 makes GTK open every window lower than the test asked for.
weston --backend=headless --width=1920 --height=1200 --socket="$WAYLAND_DISPLAY" --idle-time=0 >"$work/weston" 2>&1 &
weston=$!
trap 'kill $weston 2>/dev/null || true' EXIT
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ] && break; sleep 0.1; done
[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ] || { cat "$work/weston" >&2; echo "weston did not start" >&2; exit 1; }

# "Segmentation fault" is all a crash leaves in a CI log, and a container cannot
# choose where its cores go. So go again under gdb until it crashes there too.
# Only after a failure: gdb changes the timing, and the crash this was written
# for (#205) comes and goes. $@: the command that crashed.
backtrace() {
    local try status
    command -v gdb >/dev/null || { echo "no backtrace: gdb is not installed"; return 0; }
    for try in $(seq 20); do
        status=0
        timeout 60 gdb -batch -ex 'set disable-randomization off' -ex 'handle SIGPIPE nostop noprint pass' \
            -ex run -ex 'thread apply all bt' --args "$@" >"$work/gdb" 2>&1 || status=$?
        if grep -q '^#0 ' "$work/gdb"; then
            echo "crashed again under gdb, try $try:"
            cat "$work/gdb"
            return 0
        fi
        [ "$status" != 124 ] || { echo "no backtrace: hung under gdb, try $try"; return 0; }
    done
    echo "no backtrace: $try tries under gdb and no crash. The last one:"
    cat "$work/gdb"
}

# $1: the package. $2: what cargo calls the target. $3: which of its ignored
# tests want a display.
ran=0 failed=0
run() {
    local bin name home extra status
    bin=$(sed -nE "s#.*Executable .*$2 \((.*/$1/.*)\)#\1#p" "$work/build")
    for name in $("$bin" --ignored --list 2>/dev/null | sed -n 's/: test$//p' | grep -E "$3"); do
        extra=()
        case $name in
            # Weston draws no title bars for its clients; these want KWin and Hyprland.
            the_compositor_draws_*|hyprland_*) continue ;;
            *disabled_routing*) extra=(CORDIAL_BROWSER_ACCOUNT_ROUTING=0) ;;
            hidden_title_bar*) extra=(CORDIAL_TITLE_BAR=hidden) ;;
            # WebKit's sandbox does not start in the CI container.
            a_closed_web_window*|web_windows_*) extra=(WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1) ;;
        esac
        home=$(mktemp -d "$work/home/XXXX")
        ran=$((ran + 1))
        extra+=(HOME="$home" XDG_DATA_HOME="$home/data" XDG_CONFIG_HOME="$home/config"
            XDG_CACHE_HOME="$home/cache" XDG_STATE_HOME="$home/state")
        status=0
        env "${extra[@]}" timeout 60 "$bin" --ignored --exact "$name" >"$home/out" 2>&1 || status=$?
        if [ "$status" = 0 ]; then
            echo "ok      $name"
        else
            failed=$((failed + 1))
            echo "FAILED  $name (exit $status)"
            cat "$home/out"
            # 128 and up is a signal; a failed assertion is 101.
            [ "$status" -lt 128 ] || (export "${extra[@]}"; backtrace "$bin" --ignored --exact "$name")
        fi
    done
}
run cordial-shell src/lib.rs 'every_field_shape_actually_builds_a_widget|shown_as_written'
run cordial-shell src/main.rs '^(window::browser_|window::warning_dialog_|settings::tests::|landing::tests::|played::tests::|instructions::tests::)|shown_as_written|^quest_wizard::tests::'
run cordial-window tests/title_bar_window.rs .
run cordial-window tests/webview_window.rs .
run cordial-window tests/editor_window.rs .

echo "$ran run, $failed failed"
# None at all means a rename broke the selection above, not that all is well.
[ "$ran" -ge 20 ] && [ "$failed" -eq 0 ]
