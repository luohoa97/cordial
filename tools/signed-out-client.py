#!/usr/bin/env python3
"""Start Roblox signed out on a headless Weston, and check that it works.

    tools/signed-out-client.py --client target/debug/cordial-run \
        --build ~/.local/share/cordial/builds/2.749.0.1427 --out /tmp/result

It has to reach the landing page, draw something, open Sign In on a click, take
typed text and exit cleanly. Needs `weston`, `weston-screenshooter` and
`dbus-run-session`, and no graphics card: Weston has no dmabuf here, so Roblox
draws with OpenGL ES in software (ADR-061) and Vulkan is not covered.

`--out` gets Cordial's log and a picture per step, and is what CI uploads.
Everything Roblox's own, unpacked assets included, stays in a temporary
directory that is deleted. Exits 0 if all of it worked, 1 if not.
"""

import argparse
import os
import pathlib
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time

SCREEN = (1280, 720)
TYPED = "cordialtest"
NOT_BLANK = 200_000


class Failed(Exception):
    pass


class Run:
    def __init__(self, args, work):
        self.out = args.out
        self.log = args.out / "client.log"
        self.work = work
        self.sock = work / "ctl"
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(("CORDIAL_", "XDG_")) and k != "DISPLAY"}
        self.env |= {
            "HOME": str(work / "home"),
            "XDG_RUNTIME_DIR": str(work / "run"),
            "WAYLAND_DISPLAY": "cordial-client",
            # A machine with a graphics card should run what a CI runner runs.
            "LIBGL_ALWAYS_SOFTWARE": "1",
            "GSK_RENDERER": "cairo",
            "GTK_A11Y": "none",
        }
        for name in ("home", "run"):
            (work / name).mkdir(mode=0o700)

        self.weston = subprocess.Popen(
            # `--debug` lets weston-screenshooter in. Without `--fake-seat` there
            # is no wl_seat, and the client refuses to open a window.
            ["weston", "--backend=headless", "--renderer=pixman", "--fake-seat", "--debug", "--idle-time=0",
             f"--width={SCREEN[0]}", f"--height={SCREEN[1]}", "--socket=cordial-client"],
            env=self.env, stdout=open(args.out / "weston.log", "w"), stderr=subprocess.STDOUT)
        self.wait(10, "Weston to start", (work / "run/cordial-client").exists)

        self.client = subprocess.Popen(
            ["dbus-run-session", "--", args.client, "--lib-dir", args.build, "--apk", args.build / "base.apk",
             "--host-libc", "--game-activity", "--run", "300", "--profile", "ci"],
            env=self.env | {"CORDIAL_DEV_CONTROL": "1", "CORDIAL_DEV_CONTROL_SOCKET": str(self.sock)},
            stdout=open(self.log, "w"), stderr=subprocess.STDOUT)

    def wait(self, seconds, what, done):
        end = time.monotonic() + seconds
        while not (got := done()):
            for name in ("weston", "client"):
                program = getattr(self, name, None)
                if program and program.poll() is not None:
                    raise Failed(f"{name} ended with {program.returncode} while waiting for {what}")
            if time.monotonic() > end:
                raise Failed(f"waited {seconds} s for {what}")
            time.sleep(0.2)
        return got

    def in_log(self, pattern):
        return re.search(pattern, self.log.read_text(errors="replace"))

    def send(self, line):
        with socket.socket(socket.AF_UNIX) as c:
            c.settimeout(10)
            c.connect(str(self.sock))
            c.sendall(line.encode() + b"\n")
            reply = c.makefile().readline().strip()
        if not reply.startswith("ok"):
            raise Failed(f"{line!r} was answered {reply!r}")
        return reply

    def click(self, x, y):
        """In parts of the canvas, since Roblox lays these pages out around its centre."""
        width, height = map(int, self.in_log(r"canvas (\d+)x(\d+)").groups())
        self.send(f"move {x * width:.0f} {y * height:.0f}")
        time.sleep(0.3)
        self.send(f"click {x * width:.0f} {y * height:.0f}")

    def picture(self, name):
        """Take a picture of the whole screen and return its size in bytes."""
        shots = pathlib.Path(tempfile.mkdtemp(dir=self.work))
        subprocess.run(["weston-screenshooter"], cwd=shots, env=self.env, check=True, timeout=20,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        size = os.path.getsize(shutil.move(next(shots.glob("*.png")), self.out / f"{name}.png"))
        print(f"         {name}.png: {size} bytes", flush=True)
        return size

    def pid(self):
        return int(re.search(r"pid=(\d+)", self.send("info"))[1])

    def end(self):
        """End the client as closing its window does, and return its exit status."""
        os.kill(self.pid(), signal.SIGTERM)
        try:
            return self.client.wait(30)
        except subprocess.TimeoutExpired:
            raise Failed("the client was still running 30 s after SIGTERM") from None

    def kill(self):
        for name in ("client", "weston"):
            program = getattr(self, name, None)
            if program and program.poll() is None:
                program.kill()
                program.wait()


def check(run):
    began = time.monotonic()

    def step(text):
        print(f"{time.monotonic() - began:5.1f} s  {text}", flush=True)

    run.wait(120, "the landing page", lambda: run.in_log("app ready: Landing"))
    step("reached the landing page")

    # `app ready` comes before the page is painted.
    run.wait(60, "a picture that is not blank", lambda: run.picture("landing") > NOT_BLANK)
    step("drew the landing page")

    run.click(0.5, 0.54)
    run.wait(30, "Sign In to open", lambda: run.in_log("app ready: Login"))
    step("a click opened Sign In")

    def focused():
        run.click(0.5, 0.41)
        time.sleep(1)
        return "focus=none" not in run.send("textbox")
    run.wait(15, "a text box to take the focus", focused)
    run.send(f"text {TYPED}")
    run.wait(10, "the typed text", lambda: f" chars={len(TYPED)} " in run.send("textbox"))
    run.picture("typed")
    step("typed text arrived")

    status = run.end()
    if status:
        raise Failed(f"the client exited with {status}")
    step("exited cleanly")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--client", required=True, type=pathlib.Path, help="the cordial-run to test")
    p.add_argument("--build", required=True, type=pathlib.Path, help="a build from Cordial's store")
    p.add_argument("--out", required=True, type=pathlib.Path, help="where the log and pictures go")
    args = p.parse_args()
    args.client, args.build, args.out = args.client.resolve(), args.build.resolve(), args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="cordial-client-") as work:
        run = None
        try:
            run = Run(args, pathlib.Path(work))
            check(run)
        except Failed as e:
            print(f"FAILED: {e}", flush=True)
            if run and run.weston.poll() is None:
                run.picture("failed")
            return 1
        finally:
            if run:
                run.kill()
    return 0


if __name__ == "__main__":
    sys.exit(main())
