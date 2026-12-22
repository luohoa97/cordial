"""Unit tests for headless_compositor.py's decisions, with no display needed.

The parts that start a compositor were measured against a real one; see
`docs/adr/ADR-077-headless-harnesses-ask-for-capabilities-not-a-compositor.md`.
"""

import os
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib
from unittest import mock

import headless_compositor as hc


class FakeExecution:
    """Just enough Execution for the selector: it only asks `which`."""

    box = None

    def __init__(self, *present):
        self.present = present

    def which(self, name):
        return f"/usr/bin/{name}" if name in self.present else None


def a_session(backend="sway", marker="cordial-headless-test", **kw):
    return hc.Session(hc.BACKENDS[backend], hc.Execution(None), out_dir="/tmp/hl-test",
                      runtime_dir="/tmp/hl-test/runtime", width=1280, height=800,
                      marker=marker, display="wayland-1", **kw)


class BackendSelection(unittest.TestCase):
    def setUp(self):
        patch = mock.patch.dict(os.environ)
        patch.start()
        self.addCleanup(patch.stop)
        os.environ.pop("CORDIAL_HEADLESS_COMPOSITOR", None)

    def test_kwin_is_picked_when_it_is_the_only_compositor(self):
        self.assertEqual(
            hc._choose_backend(FakeExecution("kwin_wayland"), None, (hc.LAUNCH,)), "kwin")

    def test_installing_kwin_does_not_move_a_harness_off_sway(self):
        self.assertEqual(
            hc._choose_backend(FakeExecution("kwin_wayland", "sway"), None, (hc.LAUNCH,)),
            "sway")

    def test_a_virtual_input_test_is_never_handed_kwin(self):
        with self.assertRaises(hc.NoCompositor) as caught:
            hc._choose_backend(FakeExecution("kwin_wayland"), None,
                               (hc.LAUNCH, hc.VIRTUAL_INPUT))
        self.assertIn("virtual_input", str(caught.exception))

    def test_an_explicit_backend_that_cannot_do_the_job_says_which_part(self):
        with self.assertRaises(hc.NoCompositor) as caught:
            hc._choose_backend(FakeExecution("kwin_wayland"), "kwin",
                               (hc.LAUNCH, hc.VIRTUAL_INPUT))
        self.assertIn("virtual_input", str(caught.exception))
        self.assertIn("sway", str(caught.exception))

    def test_an_explicit_backend_that_is_not_installed_is_not_silently_replaced(self):
        with self.assertRaises(hc.NoCompositor) as caught:
            hc._choose_backend(FakeExecution("kwin_wayland"), "sway", (hc.LAUNCH,))
        self.assertIn("not on PATH", str(caught.exception))

    def test_unknown_names_are_rejected(self):
        with self.assertRaises(hc.NoCompositor):
            hc._choose_backend(FakeExecution("sway"), "cage", (hc.LAUNCH,))


class Environment(unittest.TestCase):
    HOST = {"WAYLAND_DISPLAY": "wayland-somebody-else", "DISPLAY": ":0",
            "XDG_RUNTIME_DIR": "/run/user/1000", "HOME": "/home/me",
            "DBUS_SESSION_BUS_ADDRESS": "unix:path=/run/user/1000/bus"}

    def setUp(self):
        patch = mock.patch.dict(os.environ, self.HOST, clear=True)
        patch.start()
        self.addCleanup(patch.stop)

    def test_the_compositor_gets_nothing_to_nest_into(self):
        env = a_session().compositor_env()
        for key in ("WAYLAND_DISPLAY", "DISPLAY", "DBUS_SESSION_BUS_ADDRESS"):
            self.assertNotIn(key, env)
        self.assertEqual(env["XDG_RUNTIME_DIR"], "/tmp/hl-test/runtime")

    def test_a_client_lands_in_the_session_and_keeps_the_bus_its_login_is_on(self):
        # On KWin's private bus there is no keyring. The client starts signed
        # out, writes that down, and the next ordinary launch adopts it.
        session = a_session("kwin", bus_address="unix:path=/tmp/hl-test/runtime/bus")
        env = session.env()
        self.assertEqual(env["WAYLAND_DISPLAY"], "wayland-1")
        self.assertNotIn("DISPLAY", env)
        self.assertEqual(env["DBUS_SESSION_BUS_ADDRESS"], "unix:path=/run/user/1000/bus")
        self.assertNotIn("DBUS_SESSION_BUS_ADDRESS", session.exports())
        self.assertEqual(session.compositor_env()["DBUS_SESSION_BUS_ADDRESS"],
                         "unix:path=/tmp/hl-test/runtime/bus")

    def test_the_private_environment_goes_inside_the_box_and_not_to_distrobox(self):
        box = hc.Execution("cordial")
        argv = box.wrap(["grim"], a_session().env())
        self.assertEqual(argv[:5], ["distrobox", "enter", "cordial", "--", "env"])
        self.assertIn("XDG_RUNTIME_DIR=/tmp/hl-test/runtime", argv)
        self.assertEqual(argv[argv.index("DISPLAY") - 1], "-u")
        self.assertNotIn("HOME=/home/me", argv)
        self.assertEqual(argv[-1], "grim")
        # None: `distrobox enter` inherits this process's own environment.
        self.assertIsNone(box._host_env(a_session().env()))

    def test_on_this_host_the_command_is_untouched(self):
        self.assertEqual(hc.Execution(None).wrap(["sway"], {"A": "b"}), ["sway"])


class NoFocus(unittest.TestCase):
    def start(self, *present, **kw):
        """The backend `start` launches, with nothing really started."""
        with (mock.patch.dict(os.environ), tempfile.TemporaryDirectory() as out,
              mock.patch.object(hc, "_start_sway"), mock.patch.object(hc, "_start_kwin")):
            os.environ.pop("CORDIAL_HEADLESS_COMPOSITOR", None)
            execution = FakeExecution(*present)
            execution.forced = True
            session = hc.start(out_dir=out, execution=execution, **kw)
            session.stop()
            return session.backend.name

    def test_it_moves_to_kwin_because_sway_focuses_a_lone_window_anyway(self):
        self.assertEqual(self.start("sway", "kwin_wayland"), "sway")
        self.assertEqual(self.start("sway", "kwin_wayland", no_focus=True), "kwin")

    def test_sway_is_refused_rather_than_run_focused(self):
        for backend in (None, "sway"):
            with self.assertRaises(hc.NoCompositor) as caught:
                self.start("sway", backend=backend, no_focus=True)
            self.assertIn("no_focus", str(caught.exception))

    def test_kwin_forces_the_rule(self):
        rule = hc.kwin_no_focus_rule("Cordial")
        self.assertIn("wmclass=Cordial\n", rule)
        self.assertIn("acceptfocus=false\nacceptfocusrule=2\n", rule)


class Stop(unittest.TestCase):
    def test_it_kills_what_carries_the_marker_and_nothing_else(self):
        def sleeper(arg):
            return subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)", arg])
        marker = f"cordial-headless-test-{os.getpid()}"
        ours, other = sleeper(marker), sleeper("somebody-else")
        self.addCleanup(other.wait)
        self.addCleanup(other.kill)
        session = a_session(marker=marker)
        session.runtime_dir = tempfile.mkdtemp()
        while ours.pid not in hc._marked(marker):
            pass
        session.stop()
        self.assertIsNotNone(ours.wait(5))
        self.assertIsNone(other.poll())
        self.assertFalse(os.path.exists(session.runtime_dir))


class Capture(unittest.TestCase):
    # Two pixels a row and four bytes of padding after each.
    RAW = bytes.fromhex("112233ff445566ff00000000" "778899ffaabbccff00000000")
    RGB = bytes.fromhex("112233445566" "778899aabbcc")

    def test_kwins_rgbx_is_read_as_rgb_and_the_stride_is_dropped(self):
        self.assertEqual(hc._rgb(2, 2, 12, 16, self.RAW), self.RGB)

    def test_ppm(self):
        self.assertEqual(hc._ppm(2, 2, self.RGB), b"P6\n2 2\n255\n" + self.RGB)

    def test_png(self):
        png = hc._png(2, 2, self.RGB)
        self.assertEqual(struct.unpack(">II", png[16:24]), (2, 2))
        start = png.index(b"IDAT") + 4
        (length,) = struct.unpack(">I", png[start - 8:start - 4])
        self.assertEqual(zlib.decompress(png[start:start + length]),
                         b"\0" + self.RGB[:6] + b"\0" + self.RGB[6:])

    def test_a_truncated_capture_or_unknown_format_is_refused(self):
        with self.assertRaises(RuntimeError):
            hc._rgb(2, 2, 12, 16, self.RAW[:-1])
        with self.assertRaises(RuntimeError):
            hc._rgb(2, 2, 12, 99, self.RAW)


if __name__ == "__main__":
    unittest.main()
