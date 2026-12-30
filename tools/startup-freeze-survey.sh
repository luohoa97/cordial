#!/usr/bin/env bash
# One launch of the client, with no input at all, measured. Prints one TSV row.
#
# The startup freeze is a race, so do not believe a change to it on fewer than about twenty runs in
# each arm. **It is a signed-in phenomenon:** 16 of 20 signed-in runs froze (presents stuck at 1 to
# 7) against 0 of 40 signed-out ones, so sign in before measuring it (docs/analysis/
# startup-freeze-capture.md, docs/analysis/log-startup.md).
#
#   tools/startup-freeze-survey.sh <run-number> [profile]
#
# Columns:
#
#   run         the number you passed, so rows collate
#   ready       the last `app ready:` screen the shell reached
#   presents10  vkQueuePresentKHR count ten seconds after that
#   presents25  the same fifteen seconds later
#   cookies     how many domains the saved session restored
#   verdict     FROZEN when the count stopped climbing and stayed under ten,
#               DEAD when the client had exited, NO-ANSWER when it gave no count
#   stage       the last `StartupController started: stage` the ENGINE logged
#
# **No input is driven by default**, because the freeze is reported when nobody touches the client
# while it loads, and a nudged run is not comparable with one that was not. Read the count, not the
# verdict, when a row looks odd.
#
# `COMPOSITOR=kwin` uses KWin's virtual backend and `HEADLESS_DIRECT=1` runs it on this host
# instead of in the distrobox. sway is the default wherever installed, because the recorded rates
# were measured on it. `NOFOCUS=1` needs KWin and picks it: sway ignores `no_focus` for the first
# window in a workspace (ADR-077).
#
# `GAME_ACTIVITY=0` drops `--game-activity`. Roblox's own Android build does not take that path
# (`EnableGameActivity8` is false, docs/traces/waydroid-roblox-startup.log.gz:626), and mocktail
# defaults it off because it "currently stalls V2 init on surface flags" and its lifecycle callbacks
# "can block on `android_app_set_activity_state` in some Linux shims"
# (`src/legacy/legacy_runtime.cc:2867-2873`, Apache-2.0). Cordial drives the V2 app bridge and
# GameActivity together. The default stays on so older rows stay comparable.
#
# Set `CORDIAL_POLL_COALESCE_US=0` to run the looper's idle backoff off as a control,
# `CORDIAL_BRIDGE_DELAY_MS=<n>` to hold the app bridge back before it starts the Lua app, and
# `TAG=<word>` to keep one arm's logs from overwriting another's.
#
# `LOAD=<n>` runs n busy loops for the duration of the launch. Suspect the machine before the code:
# compare arms only under the same load.
#
# `NUDGE=1` sends pointer moves through devctl from the moment the client starts until the shell is
# ready, to test the report that input while loading stops the freeze. It is not a clean measurement
# of the bug, not a fix and must not become one (AGENTS.md on synthesising input).
set -uo pipefail
RUN="${1:-0}"
PROFILE="${2:-default}"
# On unless explicitly turned off, so this switch cannot silently change what
# every previous row in this file measured.
GAME_ACTIVITY="${GAME_ACTIVITY:-1}"
[ "$GAME_ACTIVITY" = "0" ] && GAME_ACTIVITY=""
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${CORDIAL_FREEZE_OUT:-/tmp/cordial-freeze}"
mkdir -p "$OUT"
APK="${CORDIAL_APK:-$HOME/.var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client/base.apk}"
LIB="${CORDIAL_LIB_DIR:-$HOME/.cache/cordial/lib/x86_64}"
LOG="$OUT/${TAG:-run}$RUN.log"
SOCK="$HOME/.local/share/cordial/profiles/$PROFILE/devctl.sock"
COMP="$OUT/compositor-${TAG:-run}$RUN"
STATE="$COMP/state.json"

python3 "$ROOT/tools/headless_compositor.py" stop --state "$STATE" >/dev/null 2>&1 || true
sleep 3

# Windowed every time: Cordial remembers window state per profile, and inheriting fullscreen from
# the previous run is a different experiment.
printf '{\n  "fullscreen": false,\n  "maximised": false,\n  "width": null,\n  "height": null\n}\n' \
  > "$HOME/.local/share/cordial/profiles/$PROFILE/game-window.json"

# The harness picks the compositor. It is headless and its socket is under a private
# `XDG_RUNTIME_DIR`, so nothing appears on the developer's session.
#
# `NOFOCUS=1` keeps the client's window from ever taking keyboard focus, for the report that
# pressing Launch and not clicking the new window freezes it. Only KWin honours that rule for a lone
# window, so `tools/headless_compositor.py` refuses to start on sway.
COMPOSITOR_ARGS=()
[ -n "${COMPOSITOR:-}" ] && COMPOSITOR_ARGS+=(--backend "$COMPOSITOR")
[ "${HEADLESS_DIRECT:-0}" = "1" ] && COMPOSITOR_ARGS+=(--direct)
[ "${NOFOCUS:-0}" = "1" ] && COMPOSITOR_ARGS+=(--no-focus)
# The nudge arm needs the wlroots virtual pointer; `--require` makes a backend without it a startup
# error instead of an arm that silently delivers nothing.
[ "${NUDGE:-0}" = "1" ] && COMPOSITOR_ARGS+=(--require virtual_input)
if ! python3 "$ROOT/tools/headless_compositor.py" \
       start --state "$STATE" --out-dir "$COMP" --width 1280 --height 800 \
       "${COMPOSITOR_ARGS[@]}" >/dev/null; then
  printf '%s\tNO-COMPOSITOR\t-\t-\t-\t-\t-\n' "$RUN"
  exit 1
fi
# Handed to the client alone and never exported: a `distrobox enter` that
# inherits a private `XDG_RUNTIME_DIR` cannot find its container.
mapfile -t COMP_ENV < <(python3 "$ROOT/tools/headless_compositor.py" env --state "$STATE")
# The LOAD loops too: a script's background jobs ignore Ctrl-C and would disturb the next run.
trap 'kill ${LOAD_PIDS:-} 2>/dev/null; python3 "$ROOT/tools/headless_compositor.py" stop --state "$STATE" >/dev/null 2>&1 || true' EXIT

# The virtual pointer has to exist before the client connects: a seat with no input device reports
# `capabilities: 0`, and older builds never look at a pointer created afterwards.
NUDGING=
if [ "${NUDGE:-0}" = "1" ]; then
  HOLDER="${CORDIAL_HOLDER_BIN:-/tmp/cordial-wl-holders}/wl-pointer-holder"
  [ -x "$HOLDER" ] || { echo "no $HOLDER -- run tools/build-wl-holders.sh in the container" >&2; exit 1; }
  NUDGE_FIFO=$OUT/nudge.fifo
  rm -f "$NUDGE_FIFO"; mkfifo "$NUDGE_FIFO"
  python3 "$ROOT/tools/headless_compositor.py" exec --state "$STATE" -- \
    "$HOLDER" 1280 800 < "$NUDGE_FIFO" > /dev/null 2>&1 &
  NUDGE_HOLDER=$!
  exec 8> "$NUDGE_FIFO"
  sleep 1
  NUDGING=1
fi

# `LOAD=<n>` keeps n busy loops running for the launch. The freeze is a race, so contention is part
# of the harness rather than whatever else the developer happens to be running.
# The mark the engine log's freshness is judged against; see where it is used.
STAMP_BEFORE=$OUT/.stamp-${TAG:-run}$RUN
: > "$STAMP_BEFORE"

LOAD_PIDS=
for _ in $(seq 1 "${LOAD:-0}"); do
  ( while :; do :; done ) &
  LOAD_PIDS="$LOAD_PIDS $!"
done

# GDK_BACKEND=wayland explicitly: the container exports x11, and a GTK window that lands on the
# host's X server is one nobody in this harness can see.
#
# **`env`, not a bare assignment prefix.** Bash decides what is an assignment before it expands, so
# `${VAR:+VAR=value}` becomes the command name, the client never starts, and the run scores as a
# freeze.
# Cordial's stdout has no timestamps, and a frozen startup diverges from a healthy one before the
# engine's first shared log line, so the harness stamps it: through a fifo, so `$!` is still the
# client, and outside the binary, so adding it cannot invalidate the binary under test.
STDOUT_FIFO=$OUT/stdout-${TAG:-run}$RUN.fifo
rm -f "$STDOUT_FIFO"; mkfifo "$STDOUT_FIFO"
python3 -u -c '
import sys, time
t0 = time.monotonic()
for line in sys.stdin:
    sys.stdout.write("[%8.3f] %s" % (time.monotonic() - t0, line))
' < "$STDOUT_FIFO" > "$LOG" &
STAMPER=$!

env -u DISPLAY "${COMP_ENV[@]}" GDK_BACKEND=wayland CORDIAL_DEV_CONTROL=1 \
  ${CORDIAL_POLL_COALESCE_US:+CORDIAL_POLL_COALESCE_US=$CORDIAL_POLL_COALESCE_US} \
  ${CORDIAL_BRIDGE_DELAY_MS:+CORDIAL_BRIDGE_DELAY_MS=$CORDIAL_BRIDGE_DELAY_MS} \
  ${CORDIAL_REPORT_FOCUS:+CORDIAL_REPORT_FOCUS=$CORDIAL_REPORT_FOCUS} \
  "$ROOT/target/release/cordial-run" --lib-dir "$LIB" --apk "$APK" --host-libc \
  ${GAME_ACTIVITY:+--game-activity} --run 0 --profile "$PROFILE" > "$STDOUT_FIFO" 2>&1 &
CLIENT=$!

if [ -n "$NUDGING" ]; then
  # **Through devctl `move`, because input written to the virtual pointer holder does not arrive.**
  # It needs the client's socket, so this waits for that and reports how many moves it sent.
  # **Read `accepted=` in the client's own `info` before believing this arm**: one that cannot be
  # shown to have delivered has measured nothing.
  ( i=0; sent=0
    while kill -0 $CLIENT 2>/dev/null && [ $i -lt 1200 ]; do
      SK=$(ls -t "$HOME/.local/share/cordial/profiles/$PROFILE"/**/devctl.sock \
             "$HOME/.local/share/cordial/profiles/$PROFILE"/devctl.sock 2>/dev/null | head -1)
      # Newer than the stamp, or it is another client's on this profile.
      if [ -n "$SK" ] && [ "$SK" -nt "$STAMP_BEFORE" ]; then
        python3 -c "
import socket,sys
s=socket.socket(socket.AF_UNIX); s.settimeout(2)
s.connect(sys.argv[1]); s.sendall(b'move %s %s\n' % (sys.argv[2].encode(), sys.argv[3].encode()))
sys.exit(not s.recv(4096).startswith(b'ok'))
" "$SK" $((300 + i % 400)) $((300 + i % 200)) 2>/dev/null && sent=$((sent+1))
      fi
      # Every time: this loop is killed, so it has no end to write it at.
      echo "$sent" > "$OUT/nudge-sent-${TAG:-run}$RUN"
      i=$((i + 1)); sleep 0.05
    done ) &
  NUDGER=$!
fi

for _ in $(seq 1 100); do
  grep -qE "app ready: (Home|Landing)" "$LOG" && break
  kill -0 $CLIENT 2>/dev/null || break
  sleep 1
done
if [ -n "$NUDGING" ]; then
  kill "${NUDGER:-0}" 2>/dev/null
  exec 8>&-
  kill "${NUDGE_HOLDER:-0}" 2>/dev/null
fi
for lp in $LOAD_PIDS; do kill "$lp" 2>/dev/null; done

# The profile lock refuses a second client with exit 3. Stop here: `$SOCK` then
# belongs to whoever holds the profile, and its presents are not this run's.
if ! kill -0 $CLIENT 2>/dev/null; then
  sleep 1 # for the stamper to write the last lines
  if grep -F 'is already open in another Cordial client' "$LOG" >&2; then
    rm -f "$STDOUT_FIFO"
    exit 3
  fi
fi

READY=$(grep -oE "app ready: [A-Za-z]+" "$LOG" | tail -1 | cut -d' ' -f3)
[ -n "$READY" ] || READY=NEVER

ask() { timeout 10 python3 -c "
import socket
s = socket.socket(socket.AF_UNIX); s.settimeout(8)
try:
    s.connect('$SOCK'); s.sendall(b'info\n'); print(s.recv(4096).decode().strip())
except Exception as e:
    print('err', e)
" 2>/dev/null | grep -oE "presents=[0-9]+" | cut -d= -f2; }

sleep 10; P10=$(ask); sleep 15; P25=$(ask)
COOKIES=$(grep -oE "\[cookies\] restored [0-9]+ domain" "$LOG" | grep -oE "[0-9]+" | tail -1)
[ -n "$COOKIES" ] || COOKIES=none

# The engine's own log tells a frozen run from a healthy one. It prunes its own directory, so read
# it now, from `profiles/` (`instances/` holds no `_Player_` logs), and only if it is this run's, or
# a run with none is scored from the previous one. Freshness is judged against a stamp taken before
# launch, not against `$LOG`, which keeps being written after the engine stops.
ELOG=$(ls -t "$HOME/.local/share/cordial/profiles/$PROFILE/data/files/appData/logs/"*_Player_*.log 2>/dev/null | head -1)
if [ -n "$ELOG" ] && [ "$ELOG" -nt "$STAMP_BEFORE" ]; then
  STAGE=$(grep -oE "StartupController started: stage = [0-9]+" "$ELOG" | tail -1 | grep -oE "[0-9]+$")
  cp "$ELOG" "$OUT/${TAG:-run}$RUN.engine.log" 2>/dev/null
else
  ELOG=
fi
[ -n "${STAGE:-}" ] || STAGE=none

# A crash or a missing APK gives no count at all, and reading that as zero scored
# every one of them as a freeze.
VERDICT=HEALTHY
if ! kill -0 $CLIENT 2>/dev/null; then
  VERDICT=DEAD
elif [ -z "$P10" ] || [ -z "$P25" ]; then
  VERDICT=NO-ANSWER
elif [ "$P10" = "$P25" ] && [ "$P25" -lt 10 ]; then
  VERDICT=FROZEN
fi
[ -n "$P10" ] || P10=-
[ -n "$P25" ] || P25=-

# `CAPTURE=1` photographs a frozen client before it is killed. Off by default because it costs a
# gdb attach on every frozen run.
if [ "${CAPTURE:-0}" = "1" ] && [ "$VERDICT" = "FROZEN" ]; then
  CAP="$OUT/capture-${TAG:-run}$RUN"
  mkdir -p "$CAP"
  # Every ALooper: owning thread, registered descriptor count, poll and event
  # counts. This is what separates stuck from merely idle -- a backtrace shows
  # epoll_wait either way, and fds=0 means nothing but a wake can ever make
  # that poll return.
  python3 -c "
import socket
s = socket.socket(socket.AF_UNIX); s.settimeout(10)
try:
    s.connect('$SOCK'); s.sendall(b'loopers\n')
    buf=b''
    while not buf.endswith(b'\n'):
        c=s.recv(65536)
        if not c: break
        buf+=c
    print(buf.decode(errors='replace').strip())
except Exception as e:
    print('err', e)
" > "$CAP/loopers.txt" 2>&1
  # **The CPU beside the stacks**, because a spinning pump and a blocked one
  # produce identical backtraces and this is the reading everyone gets wrong.
  ps -o %cpu=,rss=,stat= -p "$CLIENT" > "$CAP/cpu.txt" 2>&1
  # gdb, not lldb: on a genuinely deadlocked client lldb produced one frame per
  # thread, twice, and gdb walked the same process and named both halves.
  PATH=/home/linuxbrew/.linuxbrew/bin:$PATH timeout 240 \
    gdb -p "$CLIENT" -batch -ex 'thread apply all bt 16' > "$CAP/bt.txt" 2>&1
  # **What the descriptors actually are.** The census names them by number;
  # /proc says whether a number is an eventfd, a pipe, a socket or a file, and
  # an epoll fd's fdinfo lists the `tfd:` it is watching. Between the two there
  # is no guessing left about what the spinning looper is waiting on.
  ls -l "/proc/$CLIENT/fd" > "$CAP/fds.txt" 2>&1
  for f in /proc/$CLIENT/fdinfo/*; do
    printf '=== %s\n' "$f" >> "$CAP/fdinfo.txt"
    cat "$f" >> "$CAP/fdinfo.txt" 2>&1
  done
  # Per-thread state, so the spinning thread can be told from the idle ones
  # without a debugger: R is running, S is sleeping.
  for t in /proc/$CLIENT/task/*; do
    printf '%s %s\n' "$(basename "$t")" "$(awk '{print $3}' "$t/stat" 2>/dev/null)" \
      >> "$CAP/threads.txt"
  done
  [ -n "$ELOG" ] && cp "$ELOG" "$CAP/engine.log" 2>/dev/null
  cp "$LOG" "$CAP/stdout.log" 2>/dev/null
  # **Run on the specimen while it is still alive.** An engine thread spinning on its app-glue pipe
  # beside a main thread with no Wayland events suggests a starvation cycle that one input event
  # should break. So poke it through devctl, never the compositor, and read the present count again.
  python3 -c "
import socket, time
def ask(line):
    s = socket.socket(socket.AF_UNIX); s.settimeout(8)
    try:
        s.connect('$SOCK'); s.sendall((line+'\n').encode())
        buf=b''
        while not buf.endswith(b'\n'):
            c=s.recv(65536)
            if not c: break
            buf+=c
        return buf.decode(errors='replace').strip()
    except Exception as e:
        return 'err %s' % e
print('before   ', ask('info'))
for i in range(20):
    ask('move %d %d' % (400+i*3, 300+i*2))
    time.sleep(0.05)
time.sleep(4)
print('after 20 pointer moves', ask('info'))
time.sleep(4)
print('4s later ', ask('info'))
" > "$CAP/poke.txt" 2>&1
  echo "captured a frozen client into $CAP" >&2
fi

kill -9 $CLIENT 2>/dev/null
kill "${STAMPER:-0}" 2>/dev/null
rm -f "$STDOUT_FIFO"
python3 "$ROOT/tools/headless_compositor.py" stop --state "$STATE" >/dev/null 2>&1 || true
printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$RUN" "$READY" "$P10" "$P25" "$COOKIES" "$VERDICT" "$STAGE"
