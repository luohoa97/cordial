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

With `--join PLACE` it is signed in instead, as the account whose
`.ROBLOSECURITY` is in ROBLOX_CI_COOKIE, and has to join that place and stay
half a minute. Nothing is kept: the log and pictures name the account, so there
is no `--out`. Exits 2 if Roblox does not accept the cookie, which says nothing
about Cordial. Use a throwaway account.
"""

import argparse
import json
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
import urllib.request

SCREEN = (1280, 720)
TYPED = "cordialtest"
NOT_BLANK = 200_000
COOKIE = "ROBLOX_CI_COOKIE"


class Failed(Exception):
    pass


def whose(session):
    """Who Roblox says `session` is. Never prints it, nor anything it answers."""
    # Checked first: http.client quotes a header value it refuses.
    if not re.fullmatch(r"[!-:<-~]+", session):
        raise Failed(f"{COOKIE} is not a cookie value; store the value alone, without its name")
    request = urllib.request.Request("https://users.roblox.com/v1/users/authenticated",
                                     headers={"Cookie": f".ROBLOSECURITY={session}", "User-Agent": "cordial-ci"})
    try:
        with urllib.request.urlopen(request, timeout=30) as reply:
            user = json.load(reply)
        return {"userId": user["id"], "username": user["name"], "displayName": user["displayName"]}
    except (OSError, ValueError, KeyError) as e:
        raise Failed(f"Roblox did not accept the cookie ({getattr(e, 'code', type(e).__name__)}): "
                     "it has expired or been signed out, or Roblox refuses it from this address") from None


def seed(home, session, user):
    """Sign the `ci` profile in, in the format of secrets/sign_in.rs."""
    profile = home / ".local/share/cordial/profiles/ci"
    profile.mkdir(parents=True)
    for name, body in (("cookies", f".roblox.com\t.ROBLOSECURITY={session}\n"),
                       ("identity", json.dumps({"schema": 1, **user}) + "\n")):
        with open(os.open(profile / name, os.O_WRONLY | os.O_CREAT, 0o600), "w") as f:
            f.write(body)


class Run:
    def __init__(self, args, work, login=None):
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
        extra = []
        if login:
            seed(work / "home", *login)
            self.env["CORDIAL_SECRET_STORE"] = "file"
            extra = ["--join-url", f"roblox://experiences/start?placeId={args.join}"]

        self.weston = subprocess.Popen(
            # `--debug` lets weston-screenshooter in. Without `--fake-seat` there
            # is no wl_seat, and the client refuses to open a window.
            ["weston", "--backend=headless", "--renderer=pixman", "--fake-seat", "--debug", "--idle-time=0",
             f"--width={SCREEN[0]}", f"--height={SCREEN[1]}", "--socket=cordial-client"],
            env=self.env, stdout=open(args.out / "weston.log", "w"), stderr=subprocess.STDOUT)
        self.wait(10, "Weston to start", (work / "run/cordial-client").exists)

        self.client = subprocess.Popen(
            ["dbus-run-session", "--", args.client, "--lib-dir", args.build, "--apk", args.build / "base.apk",
             "--host-libc", "--game-activity", "--run", "600", "--profile", "ci", *extra],
            env=self.env | {"CORDIAL_DEV_CONTROL": "1", "CORDIAL_DEV_CONTROL_SOCKET": str(self.sock)},
            stdout=open(self.log, "w"), stderr=subprocess.STDOUT, start_new_session=True)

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
            if name == "client" and program:
                # The whole group: killing dbus-run-session alone leaves the
                # client writing into the directory about to be deleted.
                try:
                    os.killpg(program.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                program.wait()
            elif program and program.poll() is None:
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


def check_join(run, place, user_id):
    began = time.monotonic()

    def step(text):
        print(f"{time.monotonic() - began:5.1f} s  {text}", flush=True)

    run.wait(60, "a start signed in", lambda: run.in_log("app start as a signed-in user"))
    step("started signed in")
    # From the engine's own report of a finished join (game_log.rs).
    def joined():
        if run.in_log("signed out; the saved identity is gone"):
            raise Failed("the client was signed out before it joined")
        return run.in_log(rf"joined place {place} \(universe \d+\) user_id={user_id}\b")
    run.wait(300, f"place {place} to be joined", joined)
    step("joined the game")
    stay = time.monotonic() + 30
    run.wait(40, "half a minute in the game", lambda: time.monotonic() > stay)
    run.pid()  # still answering
    step("stayed in the game")
    status = run.end()
    if status:
        raise Failed(f"the client exited with {status}")
    step("exited cleanly")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--client", required=True, type=pathlib.Path, help="the cordial-run to test")
    p.add_argument("--build", required=True, type=pathlib.Path, help="a build from Cordial's store")
    to = p.add_mutually_exclusive_group(required=True)
    to.add_argument("--out", type=pathlib.Path, help="where the log and pictures go")
    to.add_argument("--join", type=int, metavar="PLACE", help=f"sign in from {COOKIE} and join this place")
    args = p.parse_args()
    args.client, args.build = args.client.resolve(), args.build.resolve()
    # Popped, so that neither Weston nor the client inherits it.
    session = os.environ.pop(COOKIE, "").strip()
    login = None
    if args.join:
        try:
            login = session, whose(session)
        except Failed as e:
            print(f"FAILED: {e}", flush=True)
            return 2
    else:
        args.out = args.out.resolve()
        args.out.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="cordial-client-") as work:
        run = None
        if login:
            args.out = pathlib.Path(work)  # deleted with the rest
        try:
            run = Run(args, pathlib.Path(work), login)
            check_join(run, args.join, login[1]["userId"]) if login else check(run)
        except Failed as e:
            print(f"FAILED: {e}", flush=True)
            if not login and run and run.weston.poll() is None:
                run.picture("failed")
            return 1
        finally:
            if run:
                run.kill()
    return 0


if __name__ == "__main__":
    sys.exit(main())
