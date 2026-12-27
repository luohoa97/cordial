#!/usr/bin/env python3
"""Restart the sound server under a playing stream and check it plays again.

Starts a private PipeWire, WirePlumber and pipewire-pulse in a directory of its
own, with one null sink and no hardware, so it can neither be heard nor touch
the session it is run from. Drives `audio_probe --ticks` (native/audio_probe.cpp)
against it, stops all three, starts them again, twice over in one process, and
watches the count of frames (AAudio), drained buffers (OpenSL ES) or filled
buffers (the OpenSL ES recorder, on a null source) move. The devices are made
some time after the servers, as real ones are, which WirePlumber enumerates.
AAudio's count must never stop for a second, server or no server: Roblox's FMOD
closes a stream that does, and stays silent if it cannot open another at once.

    clang++ -std=c++17 -DCORDIAL_HAVE_PIPEWIRE=1 -DCORDIAL_HAVE_PULSE=1 \\
        -I/usr/include/pipewire-0.3 -I/usr/include/spa-0.2 native/opensles.cpp \\
        native/pipewire_backend.cpp native/aaudio.cpp native/alsa_backend.cpp \\
        native/pulse_backend.cpp native/oss_backend.cpp \\
        native/aaudio_input_callback.cpp native/audio_probe.cpp \\
        -ldl -lpthread -o /tmp/audio_probe
    tools/audio-restart-e2e.py /tmp/audio_probe [--runs N]

The pulse case is against pipewire-pulse, not the PulseAudio daemon.
"""

import array
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time

SINK, SOURCE = "cordial-e2e-null", "cordial-e2e-mic"
DEVICES = ((SINK, "Audio/Sink", "FL FR"), (SOURCE, "Audio/Source/Virtual", "MONO"))

# Label, probe command, CORDIAL_AUDIO_HOST, stream node.name prefix.
CASES = (
    ("aaudio/pipewire", "aaudio-play", "pipewire", "cordial-aaudio-"),
    ("opensles/pipewire", "play", "pipewire", "cordial-audioplayer-"),
    ("aaudio/pulse", "aaudio-play", "pulse", None),
    ("opensles-record/pipewire", "record", "pipewire", "cordial-audiorecord-"),
)


class Server:
    def __init__(self, root):
        self.root = root
        for d in ("rt", "cfg", "state"):
            os.makedirs(f"{root}/{d}", mode=0o700)
        keep = ("PATH", "LANG", "TERM")
        # Built from nothing, so no variable of the caller's can point any of
        # this at the real session.
        self.env = {k: os.environ[k] for k in keep if k in os.environ}
        self.env.update(
            HOME=root, XDG_RUNTIME_DIR=f"{root}/rt", XDG_CONFIG_HOME=f"{root}/cfg",
            XDG_STATE_HOME=f"{root}/state", PIPEWIRE_CORE="cordial-e2e",
            PIPEWIRE_REMOTE="cordial-e2e", PULSE_SERVER=f"unix:{root}/rt/pulse/native",
            DBUS_SESSION_BUS_ADDRESS=f"unix:path={root}/rt/no-bus")
        self.log = open(f"{root}/server.log", "a")
        self.procs = []

    def _spawn(self, cmd, socket):
        p = subprocess.Popen(cmd, env=self.env, stdout=self.log, stderr=self.log)
        self.procs.append(p)
        end = time.time() + 10
        while socket and not os.path.exists(socket):
            if p.poll() is not None or time.time() > end:
                sys.exit(f"{cmd[0]} did not come up; see {self.root}/server.log")
            time.sleep(0.05)

    def start(self):
        self._spawn(["pipewire"], f"{self.root}/rt/cordial-e2e")
        self._spawn(["wireplumber", "--profile", "policy"], None)
        self._spawn(["pipewire-pulse"], f"{self.root}/rt/pulse/native")
        time.sleep(1.5)
        for name, media_class, position in DEVICES:
            subprocess.run(
                ["pw-cli", "create-node", "adapter",
                 "{ factory.name=support.null-audio-sink node.name=%s media.class=%s "
                 "audio.position=[ %s ] object.linger=true }" % (name, media_class, position)],
                env=self.env, stdout=self.log, stderr=self.log, check=True, timeout=10)

    def stop(self):
        for p in reversed(self.procs):
            p.terminate()
            try:
                p.wait(5)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()
        self.procs = []

    def nodes(self):
        out = subprocess.run(["pw-dump"], env=self.env, capture_output=True, text=True, timeout=10).stdout
        try:
            return json.loads(out)
        except ValueError:
            return []

    def heard(self):
        """Whether what reaches the null sink is more than silence."""
        raw = f"{self.root}/heard.raw"
        rec = subprocess.Popen(
            ["pw-record", "--raw", "--target", SINK, "-P", "{ stream.capture.sink=true }",
             "--format", "s16", "--rate", "48000", "--channels", "2", raw],
            env=self.env, stdout=self.log, stderr=self.log)
        time.sleep(1.5)
        rec.terminate()
        rec.wait(5)
        with open(raw, "rb") as f:
            data = f.read()
        samples = array.array("h", data[:len(data) // 2 * 2])
        return sum(abs(s) > 30 for s in samples) > 24000

    def linked(self, prefix):
        """Whether a stream of ours is linked to a null device, either way round."""
        dump = self.nodes()
        props = {o["id"]: o["info"]["props"] for o in dump if o["type"] == "PipeWire:Interface:Node"}
        for o in dump:
            if o["type"] != "PipeWire:Interface:Link":
                continue
            ends = [props.get(o["info"][f"{way}-node-id"], {}) for way in ("output", "input")]
            for device, ours in (ends, ends[::-1]):
                if device.get("node.name") in (SINK, SOURCE) and (
                        ours.get("node.name", "").startswith(prefix) if prefix
                        else ours.get("client.api") == "pipewire-pulse"):
                    return True
        return False


class Probe:
    def __init__(self, server, path, cmd, host, seconds):
        self.ticks, self.lines, self.errors = [], [], []
        self.proc = subprocess.Popen(
            [path, cmd, "--ticks", "--seconds", str(seconds)],
            env=dict(server.env, CORDIAL_AUDIO_HOST=host),
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.threads = [threading.Thread(target=self._read, args=a, daemon=True)
                        for a in ((self.proc.stdout, self.lines), (self.proc.stderr, self.errors))]
        for t in self.threads:
            t.start()

    def _read(self, pipe, into):
        for line in pipe:
            into.append(line.rstrip())
            if line.startswith("TICK "):
                self.ticks.append(int(line.split()[1]))

    def advanced(self, over=1.5):
        """How far the count moved over `over` seconds."""
        time.sleep(0.6)
        before = self.ticks[-1] if self.ticks else 0
        time.sleep(over)
        return (self.ticks[-1] if self.ticks else 0) - before

    def longest_stop(self):
        """Seconds, in steps of the probe's half-second TICK."""
        longest = run = 0
        for a, b in zip(self.ticks, self.ticks[1:]):
            run = run + 1 if a == b else 0
            longest = max(longest, run)
        return longest / 2

    def cpu_seconds(self):
        with open(f"/proc/{self.proc.pid}/stat") as f:
            fields = f.read().rsplit(")", 1)[1].split()
        return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")

    def finish(self, timeout):
        try:
            code = self.proc.wait(timeout)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
            code = None
        for t in self.threads:
            t.join(2)
        return code


def one_run(server, probe_path, cmd, host, prefix, comes_back):
    """Returns (passed, summary)."""
    server.start()
    probe = Probe(server, probe_path, cmd, host, 36 if comes_back else 14)
    try:
        # The recorder sits realised but idle for three seconds first.
        end = time.time() + 10
        while not probe.ticks and time.time() < end:
            time.sleep(0.1)
        time.sleep(1)
        before = probe.advanced()
        if before <= 0:
            return False, "never played:\n" + "\n".join(probe.lines + probe.errors)
        ok = server.linked(prefix)
        summary = f"before: +{before} linked={ok}"
        aaudio = cmd == "aaudio-play"
        if cmd != "record":
            heard = server.heard()
            ok = ok and heard
            summary += f" heard={heard}"
        for _ in range(2 if comes_back else 1):
            server.stop()
            time.sleep(1)
            cpu, logged = probe.cpu_seconds(), len(probe.errors)
            during = probe.advanced(4)
            cpu, logged = probe.cpu_seconds() - cpu, len(probe.errors) - logged
            pace = during / 4 / (before / 1.5)
            ok = ok and (0.8 < pace < 1.2 if aaudio else during == 0)
            ok = ok and cpu < 0.5 and logged < 20
            summary += f"; down: +{during}, {cpu:.2f} s CPU, {logged} log line(s) in 4.6 s"
            if not comes_back:
                break
            server.start()
            time.sleep(3)
            after = probe.advanced()
            linked = server.linked(prefix)
            ok = ok and after > before / 2 and linked
            summary += f"; restarted: +{after} linked={linked}"
            if cmd != "record":
                heard = server.heard()
                ok = ok and heard
                summary += f" heard={heard}"
        code = probe.finish(30)
        if aaudio:
            ok = ok and probe.longest_stop() < 1
            summary += f"; longest stop {probe.longest_stop()} s"
        # 1 is a probe that judged the frame rate across an outage.
        ok = ok and code in (0, 1)
        return ok, f"{summary}; {'' if comes_back else 'closed with the server down, '}exit {code}"
    finally:
        probe.finish(0.1)
        server.stop()


def main():
    args = sys.argv[1:]
    runs = 1
    if "--runs" in args:
        i = args.index("--runs")
        runs = int(args[i + 1])
        del args[i:i + 2]
    probe = os.path.abspath(args[0] if args else "/tmp/audio_probe")
    failures = 0
    plan = [(c, True, runs) for c in CASES] + [(c, False, 1) for c in CASES]
    for (label, cmd, host, prefix), comes_back, count in plan:
        print(f"== {label}: {'restart' if comes_back else 'never comes back'}")
        for run in range(count):
            root = tempfile.mkdtemp(prefix="car-")
            server = Server(root)
            try:
                ok, summary = one_run(server, probe, cmd, host, prefix, comes_back)
            finally:
                server.stop()
                shutil.rmtree(root, ignore_errors=True)
            failures += not ok
            print(f"   {'ok  ' if ok else 'FAIL'} run {run + 1}: {summary}", flush=True)
    print("PASS" if not failures else f"FAIL ({failures})")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
