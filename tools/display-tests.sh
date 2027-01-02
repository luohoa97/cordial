#!/usr/bin/env bash
# The shell's and `cordial-window`'s `#[ignore]`d GTK tests, which need a display and a process each.
#
# Ignored means nobody runs them: one had been failing since launches moved to
# the build store and nothing said so. test.yml runs this, and so can you:
#
#     tools/display-tests.sh --workspace --features cordial-shell/webview,...
#
# The arguments are cargo's, so that what an earlier `cargo test` built is what
# runs. Needs `weston`, 15 for the launcher's, and `dbus-run-session`. Each test gets a headless
# compositor, a session bus and a HOME of its own, so no window, profile or
# keyring of yours is involved, and up to four run at once without taking the
# focus from each other.
set -euo pipefail

if [ -z "${CORDIAL_DISPLAY_TESTS_INNER:-}" ]; then
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    cargo test "$@" --no-run 2>&1 | tee "$work/build"
    # $1: the package. $2: what cargo calls the target. $3: which of its ignored
    # tests want a display.
    pick() {
        local bin
        bin=$(sed -nE "s#.*Executable .*$2 \((.*/$1/.*)\)#\1#p" "$work/build")
        # Weston draws no title bars for its clients; the last two want KWin and Hyprland.
        "$bin" --ignored --list 2>/dev/null | sed -n 's/: test$//p' | grep -E "$3" |
            grep -vE '^(the_compositor_draws_|hyprland_)' | sed "s#\$# $bin#" >>"$work/tests" || true
    }
    pick cordial-shell src/lib.rs '^plugin_preferences::tests::|shown_as_written'
    pick cordial-shell src/main.rs '^(window::browser_|window::warning_dialog_|settings::(general::|graphics::|roblox::|frame_rate::)?tests::|landing::tests::|played::tests::|instructions::tests::|updater::tests::|self_update::tests::|download_progress::tests::)|shown_as_written|^quest_wizard::tests::'
    pick cordial-window tests/title_bar_window.rs .
    pick cordial-window tests/webview_window.rs .
    pick cordial-window tests/editor_window.rs .

    # A CI container is root, and root gets a warning dialog before every launch.
    # 65534 is `nobody` everywhere this runs.
    user=()
    if [ "$(id -u)" = 0 ]; then
        chown 65534:65534 "$work"
        user=(setpriv --reuid=65534 --regid=65534 --clear-groups)
    fi
    # Set out here, not inside: what the bus starts on demand (an accessibility
    # bus, a keyring, portals) gets the bus's environment, and with the real
    # runtime directory it replaced the desktop's own accessibility socket.
    # And into a file, because such a helper can outlive the run holding a pipe.
    # A bus that can start nothing. The stock session config lets any call start
    # the desktop's portal and keyring services, which on KDE have no display
    # here and abort over and over.
    cat >"$work/bus.conf" <<'EOF'
<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=/tmp</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
EOF
    chmod 644 "$work/bus.conf"
    one() {
        local dir=$work/$1
        "${user[@]}" mkdir -m 700 "$dir" "$dir/run" "$dir/home"
        env -u DISPLAY CORDIAL_DISPLAY_TESTS_INNER="$dir" XDG_RUNTIME_DIR="$dir/run" HOME="$dir/home" \
            XDG_DATA_HOME="$dir/home/data" XDG_CONFIG_HOME="$dir/home/config" \
            XDG_CACHE_HOME="$dir/home/cache" XDG_STATE_HOME="$dir/home/state" \
            "${user[@]}" dbus-run-session --config-file="$work/bus.conf" -- "$0" "$2" "$3" >"$dir/log" 2>&1 </dev/null || true
    }
    jobs=$(nproc)
    [ "$jobs" -le 4 ] || jobs=4
    ran=0
    while read -r name bin; do
        while [ "$(jobs -rp | wc -l)" -ge "$jobs" ]; do wait -n || true; done
        ran=$((ran + 1))
        one "$ran" "$name" "$bin" &
    done <"$work/tests"
    wait
    ok=0
    n=0
    while read -r name _; do
        n=$((n + 1))
        # By what a pass leaves behind, so that one whose compositor never started has failed.
        if [ -e "$work/$n/ok" ]; then
            ok=$((ok + 1))
            echo "ok      $name"
        else
            echo "FAILED  $name"
            cat "$work/$n/log"
        fi
    done <"$work/tests"
    echo "$ran run, $((ran - ok)) failed"
    # Too few means a rename broke the selection above, not that all is well.
    case " $* " in
        *' --workspace '*) least=20 ;;
        *) least=5 ;;
    esac
    [ "$ran" -ge "$least" ] && [ "$ok" -eq "$ran" ]
    exit
fi

work=$CORDIAL_DISPLAY_TESTS_INNER
export WAYLAND_DISPLAY=cordial-tests GDK_BACKEND=wayland GSK_RENDERER=cairo GTK_A11Y=none
# Without a seat, which every desktop has, GTK 4.22 opens no menu. Ubuntu 24.04's weston
# 13 cannot have one, and the tests of `cordial-window` that run there need none.
seat=()
case $(weston --help 2>&1) in *--fake-seat*) seat=(--fake-seat) ;; esac
# Its own 1024x640 makes GTK open every window lower than the test asked for.
weston --backend=headless "${seat[@]}" --width=1920 --height=1200 --socket="$WAYLAND_DISPLAY" --idle-time=0 >"$work/weston" 2>&1 &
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

name=$1 bin=$2
case $name in
    *disabled_routing*) export CORDIAL_BROWSER_ACCOUNT_ROUTING=0 ;;
    hidden_title_bar*) export CORDIAL_TITLE_BAR=hidden ;;
    # WebKit's sandbox does not start in the CI container.
    a_closed_web_window*|web_*) export WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1 ;;
esac
# A hang leaves nothing to read once killed, so its stacks are taken first. Yama
# refuses gdb, which is not the test's parent, unless the test is started
# allowing this shell and its children to trace it.
may_trace=()
! setpriv --ptracer $$ true 2>/dev/null || may_trace=(setpriv --ptracer $$)
status=0
# Its own process group, to be killed along with whatever it launched. Without
# this bash also starts a background job ignoring SIGINT.
set -m
"${may_trace[@]}" "$bin" --ignored --exact "$name" &
test=$!
set +m
sleep 60 &
alarm=$!
wait -n -p ended "$test" "$alarm" || status=$?
if [ "$ended" = "$test" ]; then
    kill "$alarm" 2>/dev/null || true
else
    status=124
    echo "hung for 60 s:"
    timeout 60 gdb -batch -p "$test" -ex 'thread apply all bt' 2>&1 || echo "no backtrace"
    kill -KILL -- "-$test" 2>/dev/null || true
fi
if [ "$status" = 0 ]; then
    touch "$work/ok"
else
    echo "exit $status"
    # 128 and up is a signal; a failed assertion is 101.
    [ "$status" -lt 128 ] || backtrace "$bin" --ignored --exact "$name"
fi
