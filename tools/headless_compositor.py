#!/usr/bin/env python3
"""Start a nested compositor for a test run, on a display of its own.

Every instrument in `tools/` used to grow its own copy of the same twenty
lines: a `sway` config, `WLR_BACKENDS=headless`, a stamp file, and a
`distrobox enter` wrapper. That made the *compositor* part of every experiment,
so a result taken under one compositor could not be repeated under another
without rewriting the harness first. This module is the one place that knows
how to start one.

**Why the choice belongs to the harness and not to this file.** Sway is the
only compositor here that can hold a virtual keyboard and pointer
(`zwp_virtual_keyboard_v1`, `zwlr_virtual_pointer_v1`), so the input tests need
it. KWin has no such globals, but it does have `--virtual`, a screen-shot API
and a scriptable window list. A harness says what it needs; this module picks a
compositor that can provide it, or says in one line which capability is
missing. It never silently runs a weaker experiment.

The decision, the measurements and what each harness asks for are in
`docs/adr/ADR-077-headless-harnesses-ask-for-capabilities-not-a-compositor.md`.

Usage from Python:

    from headless_compositor import start
    with start(width=1280, height=800, out_dir="/tmp/my-run",
               required=("launch", "ipc", "screenshot")) as comp:
        print(comp.wayland_display)
        comp.screenshot("/tmp/my-run/shot.png")

Usage from a shell harness:

    python3 tools/headless_compositor.py start --state /tmp/run/comp.json \
        --width 1280 --height 800 --out-dir /tmp/run --no-focus
    mapfile -t COMP_ENV < <(python3 tools/headless_compositor.py env \
        --state /tmp/run/comp.json)
    env -u DISPLAY "${COMP_ENV[@]}" target/release/cordial-run ...
    python3 tools/headless_compositor.py exec --state /tmp/run/comp.json -- \
        /tmp/cordial-wl-holders/wl-pointer-holder 1280 800
    python3 tools/headless_compositor.py stop --state /tmp/run/comp.json

**Never export those variables for a whole script.** Rootless podman keeps its
own state under `XDG_RUNTIME_DIR`, so a `distrobox enter` that inherits the
private one is looking for a container that is not there.
"""

from __future__ import annotations

import argparse
import json
import os
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import zlib
from dataclasses import dataclass
from typing import Iterable, Sequence

# Capabilities a harness can ask for. A backend advertises what it has actually
# been made to do here; "launch" is not enough to run an input test.
LAUNCH = "launch"
IPC = "ipc"                      # list windows and move/fullscreen them
SCREENSHOT = "screenshot"        # photograph the composited output
VIRTUAL_INPUT = "virtual_input"  # wlroots virtual keyboard/pointer globals
OUTPUT_RESIZE = "output_resize"  # change the output mode while running

# Sway first, so installing KWin does not quietly change the compositor under a
# harness whose recorded numbers were taken on sway.
BACKEND_ORDER = ("sway", "kwin")

# How long a compositor may take to create its socket. The first KWin under a
# cold shader cache is the slowest thing here, and a timeout is not a result.
SOCKET_TIMEOUT = 30.0
# KWin applies a configure on its own event loop; a reading taken in the same
# turn as the write is the old one.
SETTLE_TIMEOUT = 5.0


@dataclass(frozen=True)
class Backend:
    name: str
    executable: str
    capabilities: frozenset[str]
    note: str

    def has(self, capability: str) -> bool:
        return capability in self.capabilities


BACKENDS = {
    "sway": Backend(
        "sway", "sway",
        frozenset({LAUNCH, IPC, SCREENSHOT, VIRTUAL_INPUT, OUTPUT_RESIZE}),
        "wlroots headless backend; the only backend here with virtual input"),
    "kwin": Backend(
        "kwin", "kwin_wayland",
        frozenset({LAUNCH, IPC, SCREENSHOT}),
        "KWin virtual backend; window control through KWin scripting, screenshots "
        "through ScreenShot2; no virtual keyboard or pointer globals"),
}

# A backend is listed once a client has been run under it, and these are absent
# for reasons. cage runs one client as a kiosk and exits with it, and its seat
# never gains a keyboard, which switches off the code `tools/text-input-e2e.py`
# exists to exercise. `mutter --headless` dies within a second of the engine
# presenting (`examples/pointer_capture_probe.rs`). Either would start, look
# like a test and not be one.


def backends_for(required: Iterable[str] = (LAUNCH,)) -> list[Backend]:
    """Backends that provide every capability, in preference order."""
    required = set(required)
    return [BACKENDS[n] for n in BACKEND_ORDER
            if required <= BACKENDS[n].capabilities]


# ---------------------------------------------------------------------------
# Where commands run
# ---------------------------------------------------------------------------

class Execution:
    """The environment commands run in: this host, or the project's distrobox.

    The old harnesses hardcoded `distrobox enter cordial`. That is still the
    default when distrobox is installed, because it is where the build and the
    input holders live, but a host that already has the compositor should not
    have to install a container to use the runner. `CORDIAL_HARNESS_BOX=none`
    (or `--direct`) chooses the host; `CORDIAL_HARNESS_BOX=<name>` chooses a
    named box.
    """

    def __init__(self, box: str | None, forced: bool = False):
        self.box = box
        # `forced` means the caller named this environment. When it did not,
        # `start()` may try the host if the box has no usable compositor: a KDE
        # developer with distrobox installed should not lose the KWin on their
        # own desktop to a container that never had it.
        self.forced = forced
        self._which_cache: dict[str, str | None] = {}

    @classmethod
    def from_env(cls, box: str | None = None, direct: bool = False) -> "Execution":
        env_box = os.environ.get("CORDIAL_HARNESS_BOX")
        if direct or env_box in ("none", "host", ""):
            return cls(None, forced=True)
        if box is not None:
            return cls(box, forced=True)
        if env_box:
            return cls(env_box, forced=True)
        if shutil.which("distrobox"):
            return cls("cordial")
        return cls(None, forced=True)

    def wrap(self, argv: Sequence[str], env: dict | None = None) -> list[str]:
        """The argv that runs `argv` here, with `env` applied inside the box.

        `distrobox enter` itself always runs with this process's environment.
        Rootless podman and crun look the container up under
        `XDG_RUNTIME_DIR`, so handing them the private one loses the box.
        """
        if self.box is None:
            return list(argv)
        inner: list[str] = []
        if env is not None:
            gone = (set(os.environ) | {"DISPLAY", "WAYLAND_DISPLAY"}) - set(env)
            inner = ["env"]
            for key in sorted(gone):
                inner += ["-u", key]
            inner += [f"{k}={v}" for k, v in env.items() if os.environ.get(k) != v]
        return ["distrobox", "enter", self.box, "--"] + inner + list(argv)

    def _host_env(self, env: dict | None) -> dict | None:
        return env if self.box is None else None

    def run(self, argv: Sequence[str], *, env: dict | None = None,
            timeout: float | None = None) -> subprocess.CompletedProcess:
        return subprocess.run(self.wrap(argv, env), capture_output=True, text=True,
                              env=self._host_env(env), timeout=timeout)

    def popen(self, argv: Sequence[str], *, env: dict | None = None,
              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
              stderr=subprocess.DEVNULL, text: bool = False) -> subprocess.Popen:
        return subprocess.Popen(self.wrap(argv, env), env=self._host_env(env),
                                stdin=stdin, stdout=stdout, stderr=stderr,
                                text=text, start_new_session=True)

    def which(self, name: str) -> str | None:
        if self.box is None:
            return shutil.which(name)
        if name not in self._which_cache:
            try:
                r = self.run(["bash", "-lc", f"command -v {shlex.quote(name)}"])
                self._which_cache[name] = r.stdout.strip() or None
            except OSError:
                # A named box that does not exist is reported by the selector
                # as "no compositor", not as a Python traceback.
                self._which_cache[name] = None
        return self._which_cache[name]


@dataclass
class Window:
    id: str
    caption: str
    app_id: str
    active: bool
    fullscreen: bool
    rect: tuple[int, int, int, int]
    # The client surface, not the frame. Sway's `rect` includes the container
    # and `window_rect` is the surface inside it; KWin's `frameGeometry` does
    # the same against `clientGeometry`. Harnesses that photograph a widget
    # need the surface, because the header bar shifts it down.
    client_rect: tuple[int, int, int, int]
    pid: int | None = None


class Unsupported(RuntimeError):
    """The chosen compositor has no way to do this. Says which capability."""

    def __init__(self, backend: str, capability: str, detail: str = ""):
        self.backend = backend
        self.capability = capability
        msg = f"{backend} does not provide `{capability}`"
        if detail:
            msg += f": {detail}"
        super().__init__(msg)


# ---------------------------------------------------------------------------
# Session
# ---------------------------------------------------------------------------

class Session:
    """A running nested compositor and everything started to support it."""

    def __init__(self, backend: Backend, execution: Execution, *, out_dir: str,
                 runtime_dir: str, width: int, height: int, marker: str,
                 display: str = "", bus_address: str | None = None,
                 state_path: str | None = None, app_id: str = "Cordial"):
        self.backend = backend
        self.execution = execution
        self.out_dir = out_dir
        self.runtime_dir = runtime_dir
        self.width = width
        self.height = height
        self.wayland_display = display
        self.state_path = state_path
        self.bus_address = bus_address
        # Unique to this session and in the argv of every process started for
        # it. `stop` kills by it and by nothing else.
        self.marker = marker
        self.app_id = app_id
        self.log_path = os.path.join(out_dir, f"{backend.name}.log")
        self._stopped = False

    # -- environment --------------------------------------------------------

    def env(self, extra: dict | None = None) -> dict:
        """The environment for a client that should appear in this session.

        `DISPLAY` is removed because a client that falls back to X11 would
        render on the developer's session, which is the one thing a nested run
        must not do. The session bus is left alone: a signed-in profile's
        cookies are in the keyring on the real one, and a client on the
        compositor's private bus comes up signed out.
        """
        env = dict(os.environ)
        env.pop("DISPLAY", None)
        env.pop("GNOME_SETUP_DISPLAY", None)
        env.update(self.exports())
        if extra:
            env.update(extra)
        return env

    def compositor_env(self, extra: dict | None = None) -> dict:
        """The environment for the compositor and what supports it.

        `WAYLAND_DISPLAY` must be absent, not empty: several compositors treat
        an empty value as "connect to the first socket" and nest into the
        developer's session, which is the one failure this module exists to
        prevent.
        """
        env = self.env(extra)
        env.pop("WAYLAND_DISPLAY", None)
        env.pop("DBUS_SESSION_BUS_ADDRESS", None)
        if self.bus_address:
            env["DBUS_SESSION_BUS_ADDRESS"] = self.bus_address
        return env

    def exports(self) -> dict[str, str]:
        return {"XDG_RUNTIME_DIR": self.runtime_dir,
                "WAYLAND_DISPLAY": self.wayland_display}

    def run(self, argv: Sequence[str], **kw) -> subprocess.CompletedProcess:
        return self.execution.run(argv, env=kw.pop("env", self.env()), **kw)

    def popen(self, argv: Sequence[str], **kw) -> subprocess.Popen:
        return self.execution.popen(argv, env=kw.pop("env", self.env()), **kw)

    # -- state --------------------------------------------------------------

    def to_state(self) -> dict:
        return {
            "backend": self.backend.name,
            "box": self.execution.box,
            "out_dir": self.out_dir,
            "runtime_dir": self.runtime_dir,
            "width": self.width,
            "height": self.height,
            "wayland_display": self.wayland_display,
            "bus_address": self.bus_address,
            "marker": self.marker,
            "app_id": self.app_id,
        }

    def write_state(self, path: str) -> None:
        self.state_path = path
        os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
        with open(path, "w") as fh:
            json.dump(self.to_state(), fh, indent=2)
            fh.write("\n")

    @classmethod
    def from_state(cls, path: str) -> "Session":
        with open(path) as fh:
            state = json.load(fh)
        return cls(BACKENDS[state["backend"]], Execution(state["box"], forced=True),
                   out_dir=state["out_dir"], runtime_dir=state["runtime_dir"],
                   width=state["width"], height=state["height"],
                   marker=state["marker"], display=state["wayland_display"],
                   bus_address=state["bus_address"], state_path=path,
                   app_id=state["app_id"])

    # -- windows ------------------------------------------------------------

    def windows(self) -> list[Window]:
        if self.backend.name == "sway":
            return self._sway_windows()
        if self.backend.name == "kwin":
            return self._kwin_windows()
        raise Unsupported(self.backend.name, IPC)

    def seat_capabilities(self) -> int:
        """The seat's `wl_seat.capability` bitmask: 1 pointer, 2 keyboard, 4 touch.

        A harness that needs a real keyboard and pointer asks here before it
        starts its client, because Cordial reads these once at `open()`.
        """
        if self.backend.name != "sway":
            raise Unsupported(self.backend.name, IPC, "no seat introspection")
        seats = json.loads(self._swaymsg("-t", "get_seats"))
        return int(seats[0]["capabilities"]) if seats else 0

    def window(self, pid: int) -> Window | None:
        """The window `pid` owns, or the only window there is.

        An Xwayland client's pid is not always the one the compositor records.
        """
        windows = self.windows()
        for w in windows:
            if w.pid == pid:
                return w
        return windows[0] if len(windows) == 1 else None

    def set_fullscreen(self, window: Window, on: bool) -> None:
        self._require(IPC)
        if self.backend.name == "sway":
            self._swaymsg(f"[con_id={window.id}] fullscreen {'enable' if on else 'disable'}")
        elif self.backend.name == "kwin":
            self._kwin_command({"op": "fullscreen", "id": window.id, "on": on})
            self._wait_window(window.id, lambda w: w.fullscreen == on)

    def set_geometry(self, window: Window, x: int, y: int, w: int, h: int) -> None:
        self._require(IPC)
        if self.backend.name == "sway":
            self._swaymsg(f"[con_id={window.id}] floating enable, "
                          f"resize set {w} {h}, move position {x} {y}")
        elif self.backend.name == "kwin":
            self._kwin_command({"op": "geometry", "id": window.id,
                                "x": x, "y": y, "w": w, "h": h})
            self._wait_window(window.id, lambda win: win.rect == (x, y, w, h))

    def set_floating(self, window: Window, on: bool) -> None:
        """Take a window out of (or put it back into) tiling, where it tiles.

        KWin's windows are already free-floating, so this is a no-op there; it
        exists so a harness can talk about the state it wants instead of
        writing `floating enable` only sway understands.
        """
        self._require(IPC)
        if self.backend.name == "sway":
            self._swaymsg(f"[con_id={window.id}] floating {'enable' if on else 'disable'}")

    def resize_output(self, width: int, height: int) -> None:
        self._require(OUTPUT_RESIZE)
        self._swaymsg(f"output HEADLESS-1 mode {width}x{height}")
        self.width, self.height = width, height

    def output_mode(self) -> tuple[int, int]:
        """The output's mode in pixels, which `output_rect` divides by the scale."""
        self._require(OUTPUT_RESIZE)
        mode = json.loads(self._swaymsg("-t", "get_outputs"))[0]["current_mode"]
        return (mode["width"], mode["height"])

    def output_rect(self) -> tuple[int, int, int, int]:
        """The output's rectangle, in the compositor's coordinates."""
        self._require(IPC)
        if self.backend.name == "kwin":
            # The virtual backend puts its one output at the origin.
            return (0, 0, self.width, self.height)
        rect = json.loads(self._swaymsg("-t", "get_outputs"))[0]["rect"]
        return (rect["x"], rect["y"], rect["width"], rect["height"])

    def window_origin(self, pid: int) -> tuple[int, int, int, int, int, int] | None:
        """Where a client's surface starts, plus the output and surface sizes.

        `(x_on_output, y_on_output, output_w, output_h, surface_w, surface_h)`.
        This is the reading the visibility cases need: the editor's rectangle
        is in surface coordinates, and the frame's header bar is between the
        two. Returning `None` means the window was not found, which the caller
        reports rather than photographing empty space.
        """
        win = self.window(pid)
        if win is None:
            return None
        out = self.output_rect()
        cx, cy, cw, ch = win.client_rect
        return (cx - out[0], cy - out[1], out[2], out[3], cw, ch)

    def _wait_window(self, window_id: str, predicate) -> None:
        deadline = time.time() + SETTLE_TIMEOUT
        while time.time() < deadline:
            for w in self.windows():
                if w.id == window_id and predicate(w):
                    return
            time.sleep(0.05)
        raise RuntimeError(f"{self.backend.name} did not apply the change to window "
                           f"{window_id} within {SETTLE_TIMEOUT:.0f}s")

    # -- screenshots --------------------------------------------------------

    def screenshot(self, path: str) -> str:
        self._require(SCREENSHOT)
        os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
        ppm = path.lower().endswith(".ppm")
        if self.backend.name == "sway":
            r = self.run(["grim", "-t", "ppm" if ppm else "png", path])
            if r.returncode != 0:
                raise RuntimeError(f"grim failed: {r.stderr.strip()}")
            return path
        width, height, rgb = _kwin_capture(self.bus_address)
        with open(path, "wb") as fh:
            fh.write(_ppm(width, height, rgb) if ppm else _png(width, height, rgb))
        return path

    # -- sway ---------------------------------------------------------------

    def _swaymsg(self, *args: str) -> str:
        """Run swaymsg against *this session's* compositor and return its reply.

        `ls -t sway-ipc.*.sock | head -1` picked the newest socket, which was
        another agent's compositor whenever two of these ran at once.
        """
        env = self.env({"SWAYSOCK": f"{self.runtime_dir}/sway.sock"})
        r = self.run(["swaymsg", "-r", *args], env=env)
        if r.returncode != 0:
            raise RuntimeError(f"swaymsg {' '.join(args)} failed: "
                               f"{(r.stderr or r.stdout).strip()}")
        return r.stdout

    def _sway_windows(self) -> list[Window]:
        out: list[Window] = []

        def walk(node):
            if node.get("type") in ("con", "floating_con") and (
                    node.get("app_id") or node.get("window_properties")):
                rect = node.get("rect") or {}
                view = node.get("window_rect") or {}
                out.append(Window(
                    id=str(node.get("id")),
                    caption=node.get("name") or "",
                    app_id=(node.get("app_id")
                            or (node.get("window_properties") or {}).get("class", "")),
                    active=bool(node.get("focused")),
                    fullscreen=bool(node.get("fullscreen_mode")),
                    rect=(int(rect.get("x", 0)), int(rect.get("y", 0)),
                          int(rect.get("width", 0)), int(rect.get("height", 0))),
                    pid=int(node["pid"]) if node.get("pid") else None,
                    client_rect=(int(rect.get("x", 0)) + int(view.get("x", 0)),
                                 int(rect.get("y", 0)) + int(view.get("y", 0)),
                                 int(view.get("width", 0)),
                                 int(view.get("height", 0))),
                ))
            for child in node.get("nodes", []) + node.get("floating_nodes", []):
                walk(child)

        walk(json.loads(self._swaymsg("-t", "get_tree")))
        return out

    # -- KWin ---------------------------------------------------------------

    def _require(self, capability: str) -> None:
        if not self.backend.has(capability):
            raise Unsupported(self.backend.name, capability)

    def _report_path(self) -> str:
        return os.path.join(self.runtime_dir, f"{self.marker}.json")

    def _kwin_run_script(self, source: str, marker: str) -> dict:
        """Load a KWin script that reports one JSON object back to the bridge."""
        report = self._report_path()
        if not os.path.exists(report + ".ready"):
            raise Unsupported("kwin", IPC, "the scripting bridge did not start; see "
                              f"{self.out_dir}/kwin-bridge.log")
        if os.path.exists(report):
            os.unlink(report)
        script = os.path.join(self.out_dir, f"kwin-{marker}.js")
        with open(script, "w") as fh:
            fh.write(source)
        name = f"cordial-{os.getpid()}-{marker}-{time.monotonic_ns()}"
        scripting = _kwin_interface(self.bus_address, "/Scripting", "org.kde.kwin.Scripting")
        # Overloaded, and the bindings introspect their way to the wrong one.
        scripting.loadScript(script, name, signature="ss")
        try:
            scripting.start()
            deadline = time.time() + SETTLE_TIMEOUT
            while time.time() < deadline:
                if os.path.exists(report):
                    with open(report) as fh:
                        return json.load(fh)
                time.sleep(0.02)
            raise RuntimeError(f"KWin script {marker} did not report within "
                               f"{SETTLE_TIMEOUT:.0f}s")
        finally:
            # `start` runs every loaded script. Leaving this one loaded would
            # make the next call re-run its side effect as well, which is how
            # a harmless query turns into a second fullscreen request.
            scripting.unloadScript(name)

    def _kwin_windows(self) -> list[Window]:
        source = """
var out = [];
var ws = workspace.windowList();
for (var i = 0; i < ws.length; i++) {
    var w = ws[i], g = w.frameGeometry, c = w.clientGeometry;
    out.push({id: String(w.internalId), caption: w.caption || "",
              app_id: w.resourceClass || "", active: !!w.active,
              fullscreen: !!w.fullScreen, pid: w.pid,
              rect: [g.x, g.y, g.width, g.height],
              client_rect: [c.x, c.y, c.width, c.height]});
}
callDBus("io.github.cordial.Headless", "/", "", "Report",
         JSON.stringify({windows: out}));
"""
        data = self._kwin_run_script(source, "windows")
        rows = []
        for row in data.get("windows", []):
            rows.append(Window(id=row["id"], caption=row.get("caption", ""),
                               app_id=row.get("app_id", ""),
                               active=bool(row.get("active")),
                               fullscreen=bool(row.get("fullscreen")),
                               rect=tuple(row.get("rect")),
                               pid=row.get("pid"),
                               client_rect=tuple(row["client_rect"])))
        return rows

    def _kwin_command(self, command: dict) -> None:
        payload = json.dumps(command)
        source = f"""
var command = {payload};
var ws = workspace.windowList();
var w = null;
for (var i = 0; i < ws.length; i++) {{
    if (String(ws[i].internalId) === String(command.id)) {{ w = ws[i]; break; }}
}}
if (!w) {{
    callDBus("io.github.cordial.Headless", "/", "", "Report",
             JSON.stringify({{error: "window not found"}}));
}} else {{
    if (command.op === "fullscreen") {{
        w.fullScreen = !!command.on;
    }} else if (command.op === "geometry") {{
        w.frameGeometry = {{x: command.x, y: command.y,
                            width: command.w, height: command.h}};
    }}
    callDBus("io.github.cordial.Headless", "/", "", "Report", JSON.stringify({{ok: true}}));
}}
"""
        data = self._kwin_run_script(source, f"cmd-{command['op']}")
        if data.get("error"):
            raise RuntimeError(f"KWin: {data['error']}")

    # -- teardown -----------------------------------------------------------

    def stop(self) -> None:
        """Stop every process started for this session, and only those.

        Matched on the marker in their argv, read from the host's `/proc`. A
        pid would name the `distrobox enter` wrapper rather than the compositor
        behind it, and one read back from an old state file may since have been
        given to something else.
        """
        if self._stopped:
            return
        self._stopped = True
        for sig, patience in ((signal.SIGTERM, 2.0), (signal.SIGKILL, 1.0)):
            deadline = time.time() + patience
            pids = _marked(self.marker)
            for pid in pids:
                try:
                    os.kill(pid, sig)
                except (ProcessLookupError, PermissionError):
                    pass
            while pids and time.time() < deadline:
                time.sleep(0.05)
                pids = _marked(self.marker)
            if not pids:
                break
        shutil.rmtree(self.runtime_dir, ignore_errors=True)
        if self.state_path and os.path.exists(self.state_path):
            os.unlink(self.state_path)

    def __enter__(self) -> "Session":
        return self

    def __exit__(self, *exc) -> None:
        self.stop()


# ---------------------------------------------------------------------------
# Starting
# ---------------------------------------------------------------------------

def start(width: int = 1280, height: int = 800, *, out_dir: str,
          backend: str | None = None, required: Iterable[str] = (LAUNCH,),
          execution: Execution | None = None, no_focus: bool = False,
          app_id: str = "Cordial", state_path: str | None = None,
          extra_config: str = "") -> Session:
    """Start a nested compositor and return a session for it."""
    execution = execution or Execution.from_env()
    required = tuple(required)
    try:
        backend_name = _choose_backend(execution, backend, required)
    except NoCompositor:
        if execution.forced:
            raise
        execution = Execution(None, forced=True)
        backend_name = _choose_backend(execution, backend, required)
    out_dir = os.path.abspath(out_dir)
    os.makedirs(out_dir, exist_ok=True)
    session = Session(
        BACKENDS[backend_name], execution, out_dir=out_dir,
        # Not under `out_dir`: a socket path has 108 bytes and a caller's
        # directory can use most of them. /tmp is shared with a distrobox.
        runtime_dir=tempfile.mkdtemp(prefix="cordial-hl-", dir="/tmp"),
        width=width, height=height, state_path=state_path, app_id=app_id,
        marker=f"cordial-headless-{os.getpid()}-{time.monotonic_ns()}")
    try:
        if backend_name == "sway":
            _start_sway(session, extra_config, no_focus)
        else:
            _start_kwin(session, no_focus)
        if state_path:
            session.write_state(state_path)
    except BaseException:
        session.stop()
        raise
    return session


class NoCompositor(SystemExit):
    """Nothing here can run this harness. Its message is the whole report."""


def _choose_backend(execution: Execution, explicit: str | None,
                    required: tuple[str, ...]) -> str:
    explicit = explicit or os.environ.get("CORDIAL_HEADLESS_COMPOSITOR")
    if explicit:
        if explicit not in BACKENDS:
            raise NoCompositor(f"unknown compositor `{explicit}`; choose from "
                               f"{', '.join(BACKEND_ORDER)}")
        spec = BACKENDS[explicit]
        missing = [c for c in required if not spec.has(c)]
        if missing:
            raise NoCompositor(f"{explicit} cannot run this harness: it provides no "
                               f"{', '.join(missing)}. Backends that do: "
                               + ", ".join(b.name for b in backends_for(required)))
        if not execution.which(spec.executable):
            hint = (f" inside the `{execution.box}` box" if execution.box else "")
            raise NoCompositor(f"{explicit} needs `{spec.executable}`, which is not "
                               f"on PATH{hint}")
        return explicit
    for spec in backends_for(required):
        if execution.which(spec.executable):
            return spec.name
    names = ", ".join(f"{b.name} ({b.executable})" for b in backends_for(required))
    raise NoCompositor(f"no compositor providing {', '.join(required)} was found; "
                       f"tried {names}. Set CORDIAL_HEADLESS_COMPOSITOR to choose one.")


def sway_config(session: Session, extra_config: str, no_focus: bool) -> str:
    """The sway config for one session, as a string.

    Pure so the two decisions that matter here -- the output size and whether
    an app may take focus -- can be checked without a compositor. `xwayland
    disable` is deliberate: an X11 client here would render into a display the
    harness is not photographing.
    """
    stamp = os.path.join(session.runtime_dir, "sway-display")
    lines = [
        "xwayland disable",
        f"output HEADLESS-1 mode {session.width}x{session.height}",
        "default_border none",
        "default_floating_border none",
        "focus_follows_mouse no",
    ]
    if no_focus:
        # sway ignores this for the first window in a workspace (sway(5)), so a
        # client that is alone on the output takes the focus anyway.
        lines.append(f'no_focus [app_id="{session.app_id}"]')
    if extra_config:
        lines.append(extra_config.rstrip())
    # `exec` here is sway's own command line, which runs through a shell, so
    # one level of quoting is enough. Wrapping it in `sh -c '...'` as the old
    # harnesses did meant a path with a space was quoted twice and wrote to a
    # file with a literal backslash in its name.
    lines.append(f"exec printf %s \"$WAYLAND_DISPLAY\" > {shlex.quote(stamp)}")
    return "\n".join(lines) + "\n"


def _start_sway(session: Session, extra_config: str, no_focus: bool) -> None:
    cfg = os.path.join(session.runtime_dir, f"{session.marker}.cfg")
    with open(cfg, "w") as fh:
        fh.write(sway_config(session, extra_config, no_focus))
    stamp = os.path.join(session.runtime_dir, "sway-display")
    _launch(session, ["sway", "-c", cfg],
            {"WLR_BACKENDS": "headless", "WLR_LIBINPUT_NO_DEVICES": "1",
             "WLR_HEADLESS_OUTPUTS": "1",
             "SWAYSOCK": f"{session.runtime_dir}/sway.sock"},
            lambda: os.path.exists(stamp) and os.path.getsize(stamp))
    with open(stamp) as fh:
        session.wayland_display = fh.read().strip()


def _launch(session: Session, argv: Sequence[str], extra: dict, ready) -> None:
    """Start the compositor and wait until `ready()`.

    Its output goes to a file and not to this process's stdout: a compositor
    holding that pipe leaves whoever reads the harness through one waiting for
    an EOF that only arrives when the compositor dies.
    """
    with open(session.log_path, "w") as log:
        proc = session.execution.popen(argv, env=session.compositor_env(extra),
                                       stdout=log, stderr=subprocess.STDOUT)
    deadline = time.time() + SOCKET_TIMEOUT
    while time.time() < deadline:
        if ready():
            return
        if proc.poll() is not None:
            raise RuntimeError(f"{argv[0]} exited with {proc.returncode}; "
                               f"see {session.log_path}")
        time.sleep(0.05)
    raise RuntimeError(f"{argv[0]} never came up; see {session.log_path}")


def kwin_no_focus_rule(app_id: str) -> str:
    """KWin's counterpart of sway's `no_focus`: a window rule, forced.

    Not `FocusStealingPreventionLevel=4` with another window holding the focus.
    That kept alacritty out and let every GTK and Qt client through on KWin
    6.8.4, and Cordial is a GTK client, so the arm measured the focused case.
    """
    return ("[General]\ncount=1\nrules=no-focus\n\n[no-focus]\n"
            "Description=no focus\n"
            f"wmclass={app_id}\nwmclassmatch=1\n"
            "acceptfocus=false\nacceptfocusrule=2\n")


def _start_kwin(session: Session, no_focus: bool) -> None:
    _start_private_bus(session)
    _start_bridge(session)
    # A nested KWin must not read or rewrite the developer's `kwinrc`.
    config_home = os.path.join(session.runtime_dir, "config")
    os.makedirs(config_home)
    if no_focus:
        with open(os.path.join(config_home, "kwinrulesrc"), "w") as fh:
            fh.write(kwin_no_focus_rule(session.app_id))
    socket = session.wayland_display = session.marker
    _launch(session, ["kwin_wayland", "--virtual", "--socket", socket,
                      "--width", str(session.width), "--height", str(session.height),
                      "--scale", "1", "--no-lockscreen", "--no-global-shortcuts"],
            {"KWIN_WAYLAND_NO_PERMISSION_CHECKS": "1", "XDG_CONFIG_HOME": config_home},
            lambda: os.path.exists(os.path.join(session.runtime_dir, socket)))
    # The socket exists before the D-Bus objects do. A call in that gap fails
    # like a missing build feature rather than a race.
    try:
        import dbus
    except ImportError:
        return
    deadline = time.time() + 10.0
    while True:
        try:
            _kwin_interface(session.bus_address, "/Scripting",
                            "org.freedesktop.DBus.Peer").Ping()
            return
        except dbus.DBusException as exc:
            if time.time() > deadline:
                raise RuntimeError(f"KWin's scripting interface never appeared ({exc}); "
                                   f"see {session.log_path}") from exc
            time.sleep(0.05)


# ---------------------------------------------------------------------------
# KWin's private bus and scripting bridge
# ---------------------------------------------------------------------------

def _start_private_bus(session: Session) -> None:
    """A session bus for this compositor alone, which can start nothing.

    Without one, the nested KWin registers `org.kde.KWin` on the developer's
    real bus and KDE applications start talking to the wrong compositor.

    **No service directories, and the private environment.** The stock session
    config activates services on demand in the bus's own environment. Started
    from a harness that is the developer's, and the accessibility bus and
    document portal it launched were measured creating their sockets in the
    real `XDG_RUNTIME_DIR`, over the desktop's own.
    """
    daemon = shutil.which("dbus-daemon")
    if not daemon:
        raise Unsupported("kwin", LAUNCH, "dbus-daemon is not installed")
    sock = os.path.join(session.runtime_dir, "bus")
    conf = os.path.join(session.runtime_dir, f"{session.marker}-bus.conf")
    with open(conf, "w") as fh:
        fh.write(f"""<busconfig>
  <type>session</type>
  <listen>unix:path={sock}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
""")
    with open(os.path.join(session.out_dir, "kwin-bus.log"), "w") as log:
        subprocess.Popen([daemon, f"--config-file={conf}", "--nofork"],
                         env=session.compositor_env(), stdin=subprocess.DEVNULL,
                         stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
    deadline = time.time() + 5.0
    while not os.path.exists(sock):
        if time.time() > deadline:
            raise RuntimeError(f"the private session bus never came up; see {log.name}")
        time.sleep(0.02)
    session.bus_address = f"unix:path={sock}"


def _start_bridge(session: Session) -> None:
    """A tiny D-Bus service the KWin scripts can report results into.

    KWin's script API has no file access; `callDBus` is how a script reports
    anything. Without the Python bindings this needs, the session still
    launches clients and `windows()` says why it cannot answer.
    """
    ready = session._report_path() + ".ready"
    with open(os.path.join(session.out_dir, "kwin-bridge.log"), "w") as log:
        proc = subprocess.Popen(
            [sys.executable, os.path.abspath(__file__), "--bridge", session._report_path()],
            env=session.compositor_env(), stdin=subprocess.DEVNULL,
            stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
    deadline = time.time() + 5.0
    while time.time() < deadline and proc.poll() is None and not os.path.exists(ready):
        time.sleep(0.02)


def _bridge_main(report: str) -> int:
    try:
        import dbus
        import dbus.service
        from dbus.mainloop.glib import DBusGMainLoop
        from gi.repository import GLib
    except Exception as exc:  # pragma: no cover - host dependent
        print(f"bridge unavailable: {exc}", file=sys.stderr)
        return 1
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    name = dbus.service.BusName(  # held for as long as the process runs
        "io.github.cordial.Headless", bus)

    class Bridge(dbus.service.Object):
        @dbus.service.method("io.github.cordial.Headless", in_signature="s",
                             out_signature="")
        def Report(self, payload):
            tmp = report + ".tmp"
            with open(tmp, "w") as fh:
                fh.write(str(payload))
            os.replace(tmp, report)

    Bridge(bus, "/")
    with open(report + ".ready", "w") as fh:
        fh.write("ready\n")
    GLib.MainLoop().run()
    return 0


def _kwin_interface(bus_address: str, path: str, interface: str):
    try:
        import dbus
        import dbus.bus
    except ImportError as exc:
        raise Unsupported("kwin", IPC, f"python dbus bindings are missing: {exc}") from exc
    bus = dbus.bus.BusConnection(bus_address)
    return dbus.Interface(bus.get_object("org.kde.KWin", path), interface)


def _kwin_capture(bus_address: str) -> tuple[int, int, bytes]:
    """One CaptureWorkspace, drained while the call is still in flight.

    KWin writes the whole image into the pipe passed to the call. Waiting for
    the reply first fills the pipe buffer and deadlocks both ends; measured on
    KWin 6.8.2. The reader thread is the fix, not a precaution.
    """
    iface = _kwin_interface(bus_address, "/org/kde/KWin/ScreenShot2",
                            "org.kde.KWin.ScreenShot2")
    import dbus.types
    r, w = os.pipe()
    data = bytearray()

    def drain():
        while True:
            chunk = os.read(r, 65536)
            if not chunk:
                return
            data.extend(chunk)

    reader = threading.Thread(target=drain, daemon=True)
    reader.start()
    try:
        meta = iface.CaptureWorkspace({"include-cursor": dbus.Boolean(False)},
                                      dbus.types.UnixFd(w), timeout=20)
    finally:
        os.close(w)
    reader.join(timeout=5)
    os.close(r)
    return (int(meta["width"]), int(meta["height"]),
            _rgb(int(meta["width"]), int(meta["height"]), int(meta["stride"]),
                 int(meta["format"]), data))


# ---------------------------------------------------------------------------
# Utilities
# ---------------------------------------------------------------------------

def _marked(marker: str) -> list[int]:
    """Every process but this one with `marker` in its argv. Zombies have none."""
    pids = []
    for entry in os.listdir("/proc"):
        if not entry.isdigit() or int(entry) == os.getpid():
            continue
        try:
            with open(f"/proc/{entry}/cmdline", "rb") as fh:
                if marker.encode() in fh.read():
                    pids.append(int(entry))
        except OSError:
            pass
    return pids


def _rgb(width: int, height: int, stride: int, fmt: int, data: bytes) -> bytes:
    """KWin's raw QImage as packed RGB.

    Formats 16 and 17 are RGBX8888 and RGBA8888, whose bytes are in that order
    whatever the host's endianness. Reading them as 32-bit words swapped red
    and blue and gave a plausible screenshot of the wrong colours. Anything
    else is reported rather than guessed at.
    """
    if fmt not in (16, 17):
        raise RuntimeError(f"KWin returned unsupported QImage format {fmt}")
    if len(data) < stride * height:
        raise RuntimeError("KWin returned a truncated image")
    pixels = b"".join(data[y * stride:y * stride + width * 4] for y in range(height))
    rgb = bytearray(width * height * 3)
    for channel in range(3):
        rgb[channel::3] = pixels[channel::4]
    return bytes(rgb)


def _ppm(width: int, height: int, rgb: bytes) -> bytes:
    return f"P6\n{width} {height}\n255\n".encode() + rgb


def _png(width: int, height: int, rgb: bytes) -> bytes:
    """A PNG without an image library."""
    def chunk(tag: bytes, payload: bytes) -> bytes:
        return (len(payload).to_bytes(4, "big") + tag + payload
                + zlib.crc32(tag + payload).to_bytes(4, "big"))

    rows = b"".join(b"\0" + rgb[y * width * 3:(y + 1) * width * 3] for y in range(height))
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", width.to_bytes(4, "big") + height.to_bytes(4, "big")
                    + bytes((8, 2, 0, 0, 0)))
            + chunk(b"IDAT", zlib.compress(rows, 6))
            + chunk(b"IEND", b""))


# ---------------------------------------------------------------------------
# Command line
# ---------------------------------------------------------------------------

def _cmd_start(args) -> int:
    _cmd_stop(args)
    session = start(args.width, args.height, out_dir=args.out_dir,
                    backend=args.backend, required=(LAUNCH, *args.require),
                    execution=Execution.from_env(box=args.box, direct=args.direct),
                    no_focus=args.no_focus, app_id=args.app_id, state_path=args.state)
    print(f"{session.backend.name} on {session.wayland_display}")
    return 0


def _cmd_stop(args) -> int:
    if os.path.exists(args.state):
        Session.from_state(args.state).stop()
    return 0


def _cmd_env(args) -> int:
    for key, value in Session.from_state(args.state).exports().items():
        print(f"{key}={value}")
    return 0


def _cmd_exec(args) -> int:
    session = Session.from_state(args.state)
    argv = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not argv:
        raise SystemExit("exec needs a command after --")
    env = session.env()
    wrapped = session.execution.wrap(argv, env)
    os.execvpe(wrapped[0], wrapped, session.execution._host_env(env) or os.environ)


def _cmd_screenshot(args) -> int:
    print(Session.from_state(args.state).screenshot(args.path))
    return 0


def _cmd_check(args) -> int:
    execution = Execution.from_env(box=args.box, direct=args.direct)
    print(f"execution: {'host' if execution.box is None else 'box ' + execution.box}")
    for spec in BACKENDS.values():
        found = execution.which(spec.executable)
        caps = ", ".join(sorted(spec.capabilities))
        print(f"{spec.name:<8} {'yes' if found else 'no ':3}  {caps}")
        if found:
            print(f"         {spec.note}")
    return 0


def main() -> int:
    # How this file starts its own helper; see `_start_bridge`.
    if sys.argv[1:2] == ["--bridge"]:
        return _bridge_main(sys.argv[2])

    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)

    def command(name, func, help, state=True, execution=False):
        p = sub.add_parser(name, help=help)
        p.set_defaults(func=func)
        if state:
            p.add_argument("--state", required=True, help="the session's state file")
        if execution:
            p.add_argument("--box", help="distrobox to run inside (default: `cordial` "
                                         "where distrobox is installed)")
            p.add_argument("--direct", action="store_true", help="run on this host")
        return p

    p = command("start", _cmd_start, "start a nested compositor", execution=True)
    p.add_argument("--width", type=int, default=1280)
    p.add_argument("--height", type=int, default=800)
    p.add_argument("--out-dir", required=True, help="where logs go")
    p.add_argument("--backend", choices=BACKEND_ORDER)
    p.add_argument("--require", action="append", default=[],
                   choices=(LAUNCH, IPC, SCREENSHOT, VIRTUAL_INPUT, OUTPUT_RESIZE),
                   help="capability the harness needs (repeatable)")
    p.add_argument("--no-focus", action="store_true",
                   help="refuse the client the focus (sway ignores this for a lone window)")
    p.add_argument("--app-id", default="Cordial")
    command("stop", _cmd_stop, "stop the session")
    command("env", _cmd_env, "print KEY=value lines for a client of the session")
    p = command("exec", _cmd_exec, "run a command as a client of the session")
    p.add_argument("command", nargs=argparse.REMAINDER)
    p = command("screenshot", _cmd_screenshot, "photograph the composited output")
    p.add_argument("--path", required=True)
    command("check", _cmd_check, "report which compositors and capabilities exist",
            state=False, execution=True)

    args = ap.parse_args()
    try:
        return args.func(args)
    except RuntimeError as exc:
        sys.exit(f"FAIL: {exc}")


if __name__ == "__main__":
    raise SystemExit(main())
