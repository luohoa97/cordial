#!/usr/bin/env python3
"""Load a page in an AppImage's bundled WebKitGTK, through its own AppRun.

    tools/appimage-web-check.py Cordial-*.AppImage     # or an unpacked AppDir

v0.36.2 shipped with web windows that crashed on Arch and had no HTTPS, because
no build had ever been asked to open one (ADR-032). This swaps `cordial-shell`
for the MiniBrowser in the same image and passes when a local page runs its
JavaScript, an HTTPS server signed by a trusted CA answers, one that is not is
refused, and the helpers and TLS module in use are the image's own.

The AppDir is mounted read-only, as a launched AppImage's is: a writable one
hid a fault that broke Debian. Everything runs in its own user, mount and PID
namespaces, so nothing outlives the run and no root is needed.

Needs weston or gtk4-broadwayd, dbus-run-session, openssl and util-linux. It
does not cover Roblox's sign-in, Cordial's own window, GPU drawing, or a system
that refuses unprivileged user namespaces.
"""
import glob
import http.server
import os
import shutil
import ssl
import subprocess
import sys
import tempfile
import threading
import time

# What the bundled GnuTLS reads, on every distribution.
CA_BUNDLE = "/etc/ssl/certs/ca-certificates.crt"
HELPERS = "usr/libexec/webkitgtk-6.0"
TIMEOUT = 45

PAGE = """<script>
const say = r => fetch('/result/' + r);
say('js-ran');
fetch('https://127.0.0.1:%d/').then(() => say('trusted-loaded'), () => say('trusted-refused'));
fetch('https://127.0.0.1:%d/').then(() => say('untrusted-loaded'), () => say('untrusted-refused'));
</script>"""


class Server(http.server.ThreadingHTTPServer):
    """One local server. `seen` is every path asked for, `connections` every
    TCP connection, which counts a client that hung up during the handshake."""

    def __init__(self, cert=None):
        super().__init__(("127.0.0.1", 0), Handler)
        self.page, self.seen, self.connections = "", [], 0
        self.tls = None
        if cert:
            self.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            self.tls.load_cert_chain(cert + ".pem", cert + ".key")
        threading.Thread(target=self.serve_forever, daemon=True).start()

    def get_request(self):
        sock, addr = self.socket.accept()
        self.connections += 1
        if self.tls:
            sock.settimeout(10)
            try:
                sock = self.tls.wrap_socket(sock, server_side=True)
            except OSError:
                sock.close()
                raise
        return sock, addr


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.server.seen.append(self.path)
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Access-Control-Allow-Origin", "*")
        self.end_headers()
        self.wfile.write(self.server.page.encode())

    def log_message(self, *args):
        pass


def make_certs(work):
    """`good` is signed by a CA added to the bundle, `bad` by nobody. Nothing
    else about them differs, so only trust can explain a refusal."""
    def openssl(*args):
        subprocess.run(["openssl", *args], check=True, cwd=work, stderr=subprocess.DEVNULL)

    with open(f"{work}/san", "w") as f:
        f.write("subjectAltName=IP:127.0.0.1\n")
    new = ["-newkey", "rsa:2048", "-nodes"]
    openssl("req", "-x509", *new, "-keyout", "ca.key", "-out", "ca.pem", "-days", "2",
            "-subj", "/CN=appimage-web-check")
    openssl("req", *new, "-keyout", "good.key", "-out", "good.csr", "-subj", "/CN=127.0.0.1")
    openssl("x509", "-req", "-in", "good.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-days", "2", "-extfile", "san", "-out", "good.pem")
    openssl("req", "-x509", *new, "-keyout", "bad.key", "-out", "bad.pem", "-days", "2",
            "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1")


def prepare(image):
    """Unpack, then re-enter this script as `mount` in new namespaces."""
    work = tempfile.mkdtemp(prefix="appimage-web-check-")
    # Not under `work`: a long $TMPDIR puts WebKit's sockets past the 108 bytes
    # a socket path may have, and it aborts.
    sockets = tempfile.mkdtemp(prefix="awc-", dir="/tmp")
    drop = []
    if os.geteuid() == 0:
        # A CI container is root, and a user is not. 65534 is `nobody`.
        os.chown(work, 65534, 65534)
        os.chown(sockets, 65534, 65534)
        drop = ["setpriv", "--reuid=65534", "--regid=65534", "--clear-groups"]
    try:
        if os.path.isdir(image):
            shutil.copytree(image, f"{work}/squashfs-root", symlinks=True)
        else:
            shutil.copy(image, f"{work}/image")
            os.chmod(f"{work}/image", 0o755)
            subprocess.run([*drop, "./image", "--appimage-extract"], cwd=work, check=True,
                           stdout=subprocess.DEVNULL)
        subprocess.run([*drop, "mkdir", f"{work}/home"], check=True)
        uid, gid = (65534, 65534) if drop else (os.getuid(), os.getgid())
        env = {k: v for k, v in os.environ.items()
               if k not in ("DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS")
               and not k.startswith("XDG_")}
        env.update(HOME=f"{work}/home", XDG_RUNTIME_DIR=sockets, GTK_A11Y="none")
        return subprocess.run(
            [*drop, "unshare", "--map-root-user", "--mount", "--pid", "--fork", "--kill-child",
             "--mount-proc", sys.executable, os.path.abspath(__file__), "mount", work,
             str(uid), str(gid)], env=env).returncode
    finally:
        shutil.rmtree(work, ignore_errors=True)
        shutil.rmtree(sockets, ignore_errors=True)


def mount(work, uid, gid):
    """Arrange the mounts, then drop the capabilities it took: AppRun has to
    make its own namespace as an ordinary user would."""
    if not os.path.exists(CA_BUNDLE):
        print(f"FAIL  {CA_BUNDLE} does not exist, so the image could verify nothing")
        return 1
    make_certs(work)
    with open(f"{work}/bundle", "wb") as out:
        for part in (CA_BUNDLE, f"{work}/ca.pem"):
            with open(part, "rb") as f:
                out.write(f.read() + b"\n")
    with open(f"{work}/shell", "w") as f:
        f.write(f'#!/bin/sh\nexec "$(dirname "$0")/../../{HELPERS}/MiniBrowser" "$CHECK_URL"\n')
    os.chmod(f"{work}/shell", 0o755)
    appdir = f"{work}/squashfs-root"
    for args in (["-o", "bind,ro", appdir, appdir],
                 ["--bind", f"{work}/shell", f"{appdir}/usr/bin/cordial-shell"],
                 ["--bind", f"{work}/bundle", os.path.realpath(CA_BUNDLE)]):
        subprocess.run(["mount", *args], check=True)
    try:
        open(f"{appdir}/writable", "w")
    except OSError:
        pass
    else:
        sys.exit("the AppDir is still writable, so this would not test a mounted image")
    # Portals and the accessibility bus start on their own and complain at length.
    os.dup2(os.open(f"{work}/bus.log", os.O_WRONLY | os.O_CREAT, 0o600), 2)
    os.execvp("unshare", ["unshare", "--user", f"--map-user={uid}", f"--map-group={gid}",
                          "dbus-run-session", "--", sys.executable, os.path.abspath(__file__),
                          "run", work])


def start_display(work):
    log = open(f"{work}/display.log", "w")
    sockets = os.environ["XDG_RUNTIME_DIR"]
    if shutil.which("weston"):
        cmd = ["weston", "--backend=headless", "--socket=check", "--idle-time=0"]
        env, sock = {"GDK_BACKEND": "wayland", "WAYLAND_DISPLAY": "check"}, "check"
    elif shutil.which("gtk4-broadwayd"):
        cmd = ["gtk4-broadwayd", "--unixsocket", f"{sockets}/http", ":7"]
        env, sock = {"GDK_BACKEND": "broadway", "BROADWAY_DISPLAY": ":7"}, "broadway8.socket"
    else:
        sys.exit("needs weston or gtk4-broadwayd")
    subprocess.Popen(cmd, stdout=log, stderr=log)
    for _ in range(100):
        if os.path.exists(f"{sockets}/{sock}"):
            return env
        time.sleep(0.1)
    sys.exit(f"{cmd[0]} did not start:\n" + open(f"{work}/display.log").read())


def helper(name, appdir):
    """The files mapped by the running helper `name`, if it is the image's."""
    want = os.stat(f"{appdir}/{HELPERS}/{name}")
    for exe in glob.glob("/proc/[0-9]*/exe"):
        try:
            if os.path.samestat(os.stat(exe), want):
                with open(os.path.dirname(exe) + "/maps") as f:
                    return {line.split(None, 5)[5].strip() for line in f if "/" in line}
        except OSError:
            continue
    return None


def run(work):
    os.dup2(1, 2)
    appdir = f"{work}/squashfs-root"
    good, bad, page = Server(f"{work}/good"), Server(f"{work}/bad"), Server()
    page.page = PAGE % (good.server_port, bad.server_port)
    env = dict(os.environ, CHECK_URL=f"http://127.0.0.1:{page.server_port}/", **start_display(work))
    log = open(f"{work}/app.log", "w")
    app = subprocess.Popen([f"{appdir}/AppRun"], env=env, stdout=log, stderr=log)

    def said(what):
        return f"/result/{what}" in page.seen

    deadline = time.monotonic() + TIMEOUT
    while time.monotonic() < deadline and app.poll() is None:
        if all(said(f"{t}-loaded") or said(f"{t}-refused") for t in ("trusted", "untrusted")):
            break
        time.sleep(0.2)
    status = app.poll()
    net, web = helper("WebKitNetworkProcess", appdir), helper("WebKitWebProcess", appdir)

    def only_ours(maps, name):
        found = [m for m in maps or () if name in m]
        return bool(found) and all(m.startswith(appdir) for m in found)

    checks = [
        ("MiniBrowser is still running", status is None),
        ("the page's JavaScript ran", said("js-ran")),
        ("an HTTPS page with a trusted certificate loaded", said("trusted-loaded")),
        ("an untrusted certificate was refused",
         said("untrusted-refused") and not said("untrusted-loaded") and bad.connections > 0),
        ("the network process is the image's, with the image's WebKit",
         only_ours(net, "libwebkitgtk-6.0.so")),
        ("the TLS module is the image's", only_ours(net, "libgiognutls.so")),
        ("the web process is the image's, with the image's injected bundle",
         only_ours(web, "libwebkitgtkinjectedbundle.so")),
    ]
    for name, ok in checks:
        print("ok   " if ok else "FAIL ", name)
    if all(ok for _, ok in checks):
        return 0
    print(f"\nexit status {status}, results {page.seen}, connections to the untrusted "
          f"server {bad.connections}\n--- log")
    with open(f"{work}/app.log", errors="replace") as f:
        print("".join(line for line in f if "Fontconfig" not in line and line.strip())[-6000:])
    return 1


if __name__ == "__main__":
    sys.stdout.reconfigure(line_buffering=True)
    if len(sys.argv) == 5 and sys.argv[1] == "mount":
        sys.exit(mount(*sys.argv[2:]))
    if len(sys.argv) == 3 and sys.argv[1] == "run":
        sys.exit(run(sys.argv[2]))
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    sys.exit(prepare(sys.argv[1]))
