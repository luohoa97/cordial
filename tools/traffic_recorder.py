#!/usr/bin/env python3
"""What a signed-out client sends to Roblox, recorded without its secrets.

Runs Cordial, Firefox, Chrome or WebKitGTK's MiniBrowser on a hidden
compositor, in a box with no network of its own. Every connection goes through
mitmproxy, which writes one JSON line per request: header names in order,
cookie, query and body key names, and the length and type of each value. Values
are kept only for the headers in `SAFE_HEADERS`. Two recordings can then be
compared.

    tools/traffic_recorder.py record cordial-login --web
    tools/traffic_recorder.py record firefox-login --client firefox
    tools/traffic_recorder.py compare cordial-login firefox-login --page
    tools/traffic_recorder.py selfcheck

**What a recording cannot show.** Roblox sees the recorder's connection, not the
client's: mitmproxy's TLS handshake and its HTTP/2. So a security check that
appears, or stays away, while recording says nothing about the client. The
client's own TLS hello is written beside the requests, and that is all there is
to compare it by.

**Signed-out only.** The profile is made for the run and deleted after it, there
is no option to name another, and the real ones are hidden from the client. A
run in which a session cookie turns up is stopped and its recording deleted.

Needs mitmproxy, bubblewrap, iproute2 and a compositor `headless_compositor.py`
can start; Firefox also needs `certutil` (nss). Run on Arch with KWin only so far.
"""

import argparse, collections, glob, json, os, re, shutil, signal, socket, ssl
import subprocess, sys, tempfile, threading, time, zipfile
from types import SimpleNamespace
from urllib.parse import parse_qsl, urlsplit

HERE = os.path.dirname(os.path.abspath(__file__))
HOME = os.path.expanduser("~")
CACHE = os.path.join(os.environ.get("XDG_CACHE_HOME") or f"{HOME}/.cache", "cordial-traffic-recorder")
SHARE = os.environ.get("XDG_DATA_HOME") or f"{HOME}/.local/share"
SESSION_COOKIE = ".ROBLOSECURITY"
WARM_UP = 15
LOGIN = "https://www.roblox.com/login"

# ---------------------------------------------------------------- redaction

# Headers whose value cannot hold a credential. Everything else is a length.
SAFE_HEADERS = {
    "accept", "accept-encoding", "accept-language", "cache-control", "connection", "content-type",
    "origin", "rblx-challenge-type", "roblox-platform", "sec-ch-ua", "sec-ch-ua-mobile",
    "sec-ch-ua-platform", "sec-fetch-dest", "sec-fetch-mode", "sec-fetch-site", "user-agent",
    "x-requested-with",
}


def readable(text, limit=40):
    """`text` if it reads like a name somebody chose, else only its length.

    A token can stand where a name belongs: `?<ticket>` with no `=`, an object
    keyed by an id, a path segment. Digits inside a word, or many short runs of
    capitals, are what tells one from the other.

    ponytail: a guess. Of random 16-character tokens about 1 in 20 passes, of
    32 characters 1 in 1000. A list of known names is the way out if one ever
    turns up in such a place.
    """
    def word(piece):
        if piece.isdigit():
            return len(piece) <= 3
        letters = piece.rstrip("0123456789")
        humps = re.findall(r"[A-Z]*[a-z]+|[A-Z]+", letters)
        return (len(piece) - len(letters) <= 2 and "".join(humps) == letters
                and (len(letters) <= 6 or len(letters) >= 3 * len(humps) and len(humps) <= 4))

    pieces = [p for p in re.split(r"[-_.:\[\] ]+", text) if p]
    if len(text) <= limit and all(map(word, pieces)):
        return text
    return f"<{len(text)} characters>"


def path_of(path):
    return "/".join(map(readable, path.split("/")))


def shape(value, depth=0):
    """Key names, and the type and length of what they hold."""
    if isinstance(value, dict):
        return {readable(str(k)): shape(v, depth + 1) for k, v in list(value.items())[:80]} if depth < 5 else "{..}"
    if isinstance(value, list):
        return [shape(value[0], depth + 1), f"x{len(value)}"] if value else []
    if value is None or isinstance(value, bool):
        return repr(value)
    return f"{type(value).__name__}:{len(str(value))}"


def headers(message):
    out = []
    for key, value in message.headers.items(multi=True):
        low = key.lower()
        if low in ("cookie", "set-cookie"):
            # Only the first pair of a Set-Cookie is the cookie.
            pairs = value.split(";") if low == "cookie" else value.split(";")[:1]
            names = [readable(p.split("=")[0].strip()) if "=" in p else "<no name>" for p in pairs]
            value = "names: " + ",".join(sorted(names))
        elif low == "referer":
            url = urlsplit(value)
            value = f"{url.scheme}://{url.hostname}{path_of(url.path)}"
        elif low not in SAFE_HEADERS:
            value = f"length {len(value)}"
        out.append([readable(key, 64), value[:400]])
    return out


def body(message):
    raw = message.get_content(strict=False) or b""
    if not raw:
        return None
    kind = message.headers.get("content-type", "").split(";")[0].strip().lower()
    try:
        if "json" in kind:
            return shape(json.loads(raw))
        if "urlencoded" in kind:
            return {readable(k): f"str:{len(v)}" for k, v in
                    parse_qsl(raw.decode("utf8", "replace"), keep_blank_values=True)}
    except ValueError:
        pass
    return f"{len(raw)} bytes"


def request_line(flow):
    url = urlsplit(flow.request.pretty_url)
    return {
        "kind": "request", "method": flow.request.method, "host": url.hostname, "path": path_of(url.path),
        "query": sorted({readable(k) for k, _ in parse_qsl(url.query, keep_blank_values=True)}),
        "http": flow.request.http_version, "request": headers(flow.request), "body": body(flow.request),
        "status": flow.response.status_code, "response": headers(flow.response),
        "answer": body(flow.response),
    }


def signed_in(flow):
    """Whether a session cookie went either way. `f` is a mitmproxy flow."""
    sent = [p for v in flow.request.headers.get_all("cookie") for p in v.split(";")]
    given = flow.response.headers.get_all("set-cookie") if flow.response else []
    pairs = (p.strip().partition("=") for p in sent + [v.split(";")[0] for v in given])
    return any(key.strip() == SESSION_COOKIE and value.strip() for key, _, value in pairs)


# ---------------------------------------------------------------- self-check

class FakeHeaders(list):
    """The three calls made here on mitmproxy's `Headers`."""

    def items(self, multi=True):
        return list(self)

    def get_all(self, key):
        return [v for k, v in self if k.lower() == key]

    def get(self, key, default=None):
        return next(iter(self.get_all(key)), default)


def fake_flow(content_type, content):
    """A request with a different made-up secret in every place one can be."""
    place = iter(range(100))
    planted = []

    def secret():
        # Shaped like a ticket, and different every time.
        value = f"SeCrEt{next(place):02d}qX7vK2mZ9pLw4Rt8"
        planted.append(value)
        return value

    def message(pairs, raw):
        return SimpleNamespace(headers=FakeHeaders(pairs), get_content=lambda strict=False: raw)

    filled = re.sub(rb"@", lambda _: secret().encode(), content)
    request = message([
        ("User-Agent", "Mozilla/5.0"), ("Cookie", f"{SESSION_COOKIE}={secret()}; GuestData=U={secret()}; {secret()}"),
        ("Referer", f"https://www.roblox.com/login/{secret()}?ticket={secret()}#{secret()}"),
        ("Authorization", f"Bearer {secret()}"), ("X-CSRF-TOKEN", secret()), ("rbx-authentication-ticket", secret()),
        ("Content-Type", content_type)], filled)
    request.method, request.http_version = "POST", "HTTP/2.0"
    request.pretty_url = (f"https://user:{secret()}@auth.roblox.com/v2/login/{secret()}"
                          f"?ticket={secret()}&{secret()}#{secret()}")
    response = message([
        ("Set-Cookie", f"{SESSION_COOKIE}={secret()}; domain=.roblox.com; path=/{secret()}"),
        ("Location", f"https://www.roblox.com/home?token={secret()}"), ("Content-Type", content_type)], filled)
    response.status_code = 200
    return SimpleNamespace(request=request, response=response), planted


SELF_CHECK_BODIES = {
    "application/json": b'{"password": "@", "@": 1, "nested": {"list": [{"token": "@"}]}, "text": "{\\"token\\": \\"@\\"}"}',
    "application/json; charset=broken": b'{"password": "@"',
    "application/x-www-form-urlencoded": b"username=@&password=@&@",
    "text/plain": b"password=@",
    "multipart/form-data; boundary=x": b'--x\r\nContent-Disposition: form-data; name="password"\r\n\r\n@\r\n--x--',
}


def self_check():
    """Feed fake secrets through the redaction, without a network. Returns what leaked."""
    leaks = []
    for content_type, content in SELF_CHECK_BODIES.items():
        flow, planted = fake_flow(content_type, content)
        written = json.dumps(request_line(flow))
        for value in planted:
            # Pieces too, so that a cut-off secret is a leak like a whole one.
            if any(value[i:i + 8] in written for i in range(len(value) - 7)):
                leaks.append(f"{content_type}: {value}")
        if not signed_in(flow):
            leaks.append(f"{content_type}: the session cookie was not noticed")
    return leaks


# ---------------------------------------------------------------- mitmproxy's side

class Recorder:
    def __init__(self, path, begun):
        self.out, self.begun = open(path, "a", buffering=1), begun

    def write(self, line):
        # The warm-up launch is not part of the recording, unless it was signed in.
        if os.path.exists(self.begun) or line["kind"] == "signed in":
            self.out.write(json.dumps(line) + "\n")

    def safely(self, make):
        # A traceback can quote what it tripped over, so only its type is kept.
        try:
            self.write(make())
        except Exception as error:
            self.write({"kind": "error", "what": type(error).__name__})

    def tls_clienthello(self, data):
        hello, grease = data.client_hello, lambda n: n & 0x0F0F == 0x0A0A
        if hello.sni:
            # The box answers every name with one address; the hello says which was meant.
            data.context.server.address = (hello.sni, 443)
            data.context.server.sni = hello.sni
        fields = dict(hello.extensions)
        numbers = lambda raw: [int.from_bytes(raw[i:i + 2], "big") for i in range(0, len(raw) - 1, 2)]
        real = lambda ns: [n for n in ns if not grease(n)]
        self.safely(lambda: {
            "kind": "tls", "host": hello.sni, "alpn": [a.decode("latin1") for a in hello.alpn_protocols],
            "ciphers": real(hello.cipher_suites), "extensions": real(e for e, _ in hello.extensions),
            "groups": real(numbers(fields.get(10, b"")[2:])), "versions": real(numbers(fields.get(43, b"")[1:])),
            "grease": any(map(grease, hello.cipher_suites))})

    def tls_failed_client(self, data):
        self.write({"kind": "refused", "host": data.conn.sni})

    def request(self, flow):
        self.stop_if_signed_in(flow)

    def response(self, flow):
        self.stop_if_signed_in(flow)
        self.safely(lambda: request_line(flow))

    def error(self, flow):
        # Without the reason: an HTTP/2 error quotes the header it is about.
        self.safely(lambda: {"kind": "failed", "host": flow.request.host,
                             "path": path_of(urlsplit(flow.request.path).path)})

    def stop_if_signed_in(self, flow):
        if signed_in(flow):
            self.write({"kind": "signed in"})
            if flow.killable:
                flow.kill()
            from mitmproxy import ctx
            ctx.master.shutdown()


# Set by `record`, which hands this same file to mitmdump as its script. mitmproxy
# also takes the module's own functions for hooks, so none may be called `load`,
# `request`, `response` or another of its event names.
if os.environ.get("CORDIAL_TRAFFIC_OUT"):
    addons = [Recorder(os.environ["CORDIAL_TRAFFIC_OUT"], os.environ["CORDIAL_TRAFFIC_BEGUN"])]


# ---------------------------------------------------------------- the box

def join(a, b):
    def pump(source, sink):
        try:
            while data := source.recv(65536):
                sink.sendall(data)
        except OSError:
            pass
        for end in (source, sink):
            try:
                end.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
    for pair in ((a, b), (b, a)):
        threading.Thread(target=pump, args=pair, daemon=True).start()


def relay(listener, connect):
    def run():
        while True:
            try:
                taken = listener.accept()[0]
            except OSError:
                return
            try:
                join(taken, connect())
            except OSError:
                taken.close()
    threading.Thread(target=run, daemon=True).start()


def answer_names():
    """Every name is 127.0.0.2, except the ones a browser looks up for itself."""
    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.bind(("127.0.0.1", 53))
    while True:
        query, sender = server.recvfrom(4096)
        at, labels = 12, []
        while query[at]:
            labels.append(query[at + 1:at + 1 + query[at]].decode("latin1"))
            at += query[at] + 1
        own = re.search(r"mozilla|firefox|gvt1|google", ".".join(labels))
        wanted = query[at + 1:at + 3] == b"\0\1" and not own
        record = b"\xc0\x0c\0\1\0\1\0\0\0\x3c\0\4\x7f\0\0\2" if wanted else b""
        server.sendto(query[:2] + b"\x81\x80\0\1" + (b"\0\1" if record else b"\0\0") + b"\0\0\0\0"
                      + query[12:at + 5] + record, sender)


def client_command(job, env):
    box, url = job["box"], job["url"]
    if job["client"] == "firefox":
        profile = f"{box}/firefox"
        os.makedirs(profile)
        quiet = {"network.trr.mode": 5, "network.captive-portal-service.enabled": False, "security.OCSP.enabled": 0,
                 "datareporting.policy.dataSubmissionEnabled": False, "browser.shell.checkDefaultBrowser": False,
                 "network.http.http3.enable": False}
        with open(f"{profile}/user.js", "w") as prefs:
            prefs.writelines(f'user_pref("{k}", {json.dumps(v)});\n' for k, v in quiet.items())
        store = f"sql:{profile}"
        subprocess.run(["certutil", "-N", "--empty-password", "-d", store], check=True)
        subprocess.run(["certutil", "-A", "-n", "recorder", "-t", "C,,", "-i", job["ca"], "-d", store], check=True)
        return [job["program"], "--no-remote", "--profile", profile, url]
    if job["client"] == "chrome":
        # Root inside the box, so Chrome's own sandbox cannot start.
        return [job["program"], "--no-sandbox", "--ozone-platform=wayland", "--no-first-run", "--disable-quic",
                "--ignore-certificate-errors", f"--user-data-dir={box}/chrome", url]
    if job["client"] == "webkit":
        return [job["program"], "--private", url]

    env.update(CORDIAL_SECRET_STORE="file", CORDIAL_AUDIO_HOST="pulse", PULSE_SERVER="unix:/nonexistent",
               PIPEWIRE_REMOTE="nonexistent")
    if job["web"]:
        env.update(CORDIAL_WEBVIEW_TEST=url, CORDIAL_WEBVIEW_TEST_NATIVE="1")
    profile = f"{env['XDG_DATA_HOME']}/cordial/profiles/default"
    os.makedirs(profile)
    # The engine otherwise trusts only the certificates built into it.
    with open(f"{profile}/flags.json", "w") as flags:
        json.dump({"DFFlagHttpUseEmbeddedCaCerts": False}, flags)
    return [job["program"], "--lib-dir", job["build"], "--apk", f"{job['build']}/base.apk", "--host-libc",
            "--game-activity", "--profile", "default"]


def inside(job):
    """Runs as pid 2 of the box: names, port 443, a compositor and the client."""
    from headless_compositor import Execution, start
    subprocess.run(["ip", "link", "set", "lo", "up"], check=True)
    threading.Thread(target=answer_names, daemon=True).start()

    def recorder():
        link = socket.socket(socket.AF_UNIX)
        link.connect(job["socket"])
        return link

    relay(socket.create_server(("127.0.0.2", 443), backlog=128), recorder)

    box = job["box"]
    for key in list(os.environ):
        # A setting of the caller's could name a real profile.
        if key.startswith("CORDIAL_") and key != "CORDIAL_HEADLESS_COMPOSITOR":
            del os.environ[key]
    os.environ.update({f"XDG_{k.upper()}_HOME": f"{box}/{k}" for k in ("data", "cache", "config", "state")},
                      HOME=box, GTK_A11Y="none", GSETTINGS_BACKEND="memory", GDK_BACKEND="wayland")
    with start(1280, 800, out_dir=f"{box}/compositor", execution=Execution(None)) as screen:
        env = screen.env()
        command = client_command(job, env)

        def launch(seconds, log):
            engine = job["client"] == "cordial"
            with open(f"{box}/{log}", "w") as out:
                client = subprocess.Popen(command + ["--run", str(seconds)] * engine, env=env,
                                          stdin=subprocess.DEVNULL, stdout=out, stderr=out)
            try:
                client.wait(seconds + 20 * engine)
            except subprocess.TimeoutExpired:
                client.terminate()

        if job["client"] == "cordial":
            # On a profile's first launch the engine takes the certificate flag
            # only after its first 30 or so requests, which then fail. The second
            # usually has it from the start; `refused_by_engine` says if not.
            launch(WARM_UP, "warm-up.log")
        open(f"{box}/recording", "w").close()
        launch(job["seconds"], "client.log")


# ---------------------------------------------------------------- record

def need(*programs, package):
    """The first of `programs` that is installed."""
    for program in programs:
        if found := shutil.which(program):
            return found
    sys.exit(f"{programs[0]} is not installed (package: {package})")


def newest_build():
    builds = [os.path.dirname(p) for p in glob.glob(f"{SHARE}/cordial/builds/*/libroblox.so")]
    if not builds:
        sys.exit("no Roblox build found: start Cordial once, or name one with --build")
    return max(builds, key=os.path.getmtime)


def cordial_job(args):
    exe = args.program or next(filter(os.path.exists, [
        f"{os.path.dirname(HERE)}/target/release/cordial-run", shutil.which("cordial-run") or ""]), None)
    build = os.path.abspath(args.build) if args.build else newest_build()
    for wanted in (exe, f"{build}/libroblox.so", f"{build}/base.apk"):
        if not wanted or not os.path.exists(wanted):
            sys.exit(f"{wanted or 'cordial-run'} does not exist; see --program and --build")
    # Cordial fetches this document itself, trusting only its built-in
    # certificates, so in the box it has to be there already, and be younger than
    # six hours. The copy is: `copyfile` does not keep the time.
    cache = os.environ.get("XDG_CACHE_HOME") or f"{HOME}/.cache"
    settings = f"{cache}/cordial/enginesettings.json"
    if not os.path.exists(settings):
        sys.exit("Roblox's settings document is not cached yet: start Cordial once first")
    return os.path.abspath(exe), build, settings


def unpack_assets(apk, folder, ca):
    """Unpack the APK's assets as Cordial would, with the recorder's certificate among the engine's.

    Cordial unpacks them itself unless the stamp names this APK; see
    `crates/cordial-update/src/cache.rs`.
    """
    with zipfile.ZipFile(apk) as archive:
        for entry in archive.namelist():
            if entry.startswith("assets/"):
                archive.extract(entry, os.path.dirname(folder))
    with open(f"{folder}/ssl/cacert.pem", "a") as trusted, open(ca) as own:
        trusted.write("\n" + own.read())
    apk = os.path.realpath(apk)
    with open(f"{folder}/.from", "w") as stamp:
        stamp.write(f"{os.path.getsize(apk)} {int(os.stat(apk).st_mtime)} {apk}")


def certificate_binds(box, ca):
    """Trust the recorder's certificate inside the box: the bundle file, and p11-kit's folders."""
    binds = []
    paths = ssl.get_default_verify_paths()
    bundle = os.path.realpath(paths.cafile or paths.openssl_cafile)
    if not os.path.exists(bundle):
        sys.exit("cannot find this system's certificate bundle")
    with open(f"{box}/bundle.pem", "wb") as out:
        for source in (bundle, ca):
            with open(source, "rb") as pem:
                out.write(pem.read() + b"\n")
    binds += ["--ro-bind", f"{box}/bundle.pem", bundle]
    for n, folder in enumerate(("/etc/ca-certificates/trust-source/anchors", "/etc/pki/ca-trust/source/anchors")):
        if os.path.isdir(folder):
            shutil.copytree(folder, f"{box}/anchors{n}")
            shutil.copy(ca, f"{box}/anchors{n}/")
            binds += ["--ro-bind", f"{box}/anchors{n}", folder]
    return binds


def refused_by_engine(profile):
    """Addresses the engine's own log of its last launch gives a certificate failure for."""
    logs = glob.glob(f"{profile}/**/appData/logs/*_Player_*.log", recursive=True)
    if not logs:
        return ["(the engine left no log to check)"]
    with open(max(logs, key=os.path.getmtime), errors="replace") as log:
        failed = [line for line in log if "TlsVerificationFail" in line]
    urls = [urlsplit(url) for line in failed for url in re.findall(r'url:\{ "([^"]*)"', line)]
    return sorted({f"{url.hostname}{path_of(url.path)}" for url in urls}) or failed and ["(addresses not logged)"]


def record(args):
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,60}", args.label):
        sys.exit("a label is letters, digits, dots and dashes")
    if leaks := self_check():
        sys.exit("the redaction self-check failed, so nothing is recorded:\n  " + "\n  ".join(leaks))
    mitmdump = need("mitmdump", package="mitmproxy")
    bwrap = need("bwrap", package="bubblewrap")
    need("ip", package="iproute2")
    need("sway", "kwin_wayland", package="sway or kwin")
    build = settings = None
    if args.client == "cordial":
        program, build, settings = cordial_job(args)
    elif args.client == "firefox":
        program = args.program or need("firefox", package="firefox")
        need("certutil", package="nss")
    elif args.client == "chrome":
        program = args.program or need("google-chrome-stable", "chromium", package="google-chrome or chromium")
    else:
        program = args.program or next(iter(glob.glob("/usr/lib*/**/webkitgtk-6.0/MiniBrowser", recursive=True)), None)
        if not program:
            sys.exit("WebKitGTK's MiniBrowser is not installed (package: webkitgtk-6.0)")
    if not shutil.which(program):
        sys.exit(f"{program} is not a program that can be run")

    os.makedirs(CACHE, mode=0o700, exist_ok=True)
    out = f"{CACHE}/{args.label}.jsonl"
    box = tempfile.mkdtemp(prefix=f"box-{args.label}-", dir=CACHE)
    keep = args.keep
    with socket.create_server(("127.0.0.1", 0)) as free:
        port = free.getsockname()[1]
    if os.path.exists(out):
        os.unlink(out)
    proxy = subprocess.Popen(
        [mitmdump, "-q", "--mode", "reverse:https://roblox.com", "--set", "keep_host_header=true",
         "--set", "connection_strategy=lazy", "--set", f"confdir={box}/ca", "--listen-host", "127.0.0.1",
         "-p", str(port), "-s", os.path.abspath(__file__)],
        env={**os.environ, "CORDIAL_TRAFFIC_OUT": out, "CORDIAL_TRAFFIC_BEGUN": f"{box}/recording"},
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    ca = f"{box}/ca/mitmproxy-ca-cert.pem"
    try:
        until = time.monotonic() + 20
        while not (os.path.exists(ca) and socket.socket().connect_ex(("127.0.0.1", port)) == 0):
            if proxy.poll() is not None or time.monotonic() > until:
                sys.exit("mitmdump did not start; run it by hand to see why")
            time.sleep(0.2)
        if settings:
            os.makedirs(f"{box}/cache/cordial")
            shutil.copyfile(settings, f"{box}/cache/cordial/enginesettings.json")
            unpack_assets(f"{build}/base.apk", f"{box}/cache/cordial/assets", ca)

        link = socket.socket(socket.AF_UNIX)
        link.bind(f"{box}/s")
        link.listen(128)
        relay(link, lambda: socket.create_connection(("127.0.0.1", port)))

        for file, text in {"resolv.conf": "nameserver 127.0.0.1\n", "hosts": "127.0.0.1 localhost\n",
                           "nsswitch.conf": "passwd: files\ngroup: files\nhosts: files dns\n"}.items():
            with open(f"{box}/{file}", "w") as handle:
                handle.write(text)
        job = {"client": args.client, "program": program, "build": build, "box": box, "ca": ca, "socket": f"{box}/s",
               "url": args.url, "web": args.web, "seconds": args.seconds}
        # Everything is read-only but the box, and real profiles are not there at all.
        command = [bwrap, "--die-with-parent", "--unshare-pid", "--unshare-net", "--unshare-user", "--uid", "0",
                   "--gid", "0", "--cap-add", "ALL", "--ro-bind", "/", "/", "--dev-bind", "/dev", "/dev",
                   "--proc", "/proc", "--tmpfs", "/tmp"]
        for private in ("/run/user", f"{SHARE}/cordial/profiles", f"{HOME}/.local/share/cordial/profiles",
                        f"{HOME}/.local/share/keyrings", f"{HOME}/.mozilla", f"{HOME}/.config/google-chrome",
                        f"{HOME}/.config/chromium", f"{HOME}/.config/mozilla", f"{HOME}/.var/app"):
            if os.path.isdir(private):
                command += ["--tmpfs", private]
        command += ["--bind", box, box]
        for file in ("resolv.conf", "hosts", "nsswitch.conf"):
            command += ["--ro-bind", f"{box}/{file}", os.path.realpath(f"/etc/{file}")]
        command += certificate_binds(box, ca) + ["--", sys.executable, os.path.abspath(__file__), "_inside", json.dumps(job)]
        print(f"recording {args.client} for {args.seconds} s, signed out, on a hidden screen", flush=True)
        # Not under the caller's runtime directory, whose accessibility socket a second bus replaces.
        env = {k: v for k, v in os.environ.items() if k not in ("XDG_RUNTIME_DIR", "WAYLAND_DISPLAY", "DISPLAY",
                                                              "DBUS_SESSION_BUS_ADDRESS")}
        status = subprocess.run(command, env=env).returncode
        lines = read_recording(args.label)
        if any(line["kind"] == "signed in" for line in lines):
            os.unlink(out)
            keep = False  # The client saved that session in the box.
            sys.exit("a signed-in session turned up, so the run was stopped and the recording deleted")
        requests = sum(line["kind"] == "request" for line in lines)
        if status or not requests or proxy.poll() is not None:
            keep = True
            sys.exit(f"the recording is not usable ({requests} requests, status {status}, "
                     f"mitmdump {'stopped early' if proxy.poll() is not None else 'ran'}); see {box}/client.log")
        if args.client == "cordial" and not any(line["kind"] == "request" and from_engine(line) for line in lines):
            keep = True
            sys.exit(f"Roblox's engine sent nothing the recorder could read, only the web window did; see {box}/client.log")
        print(f"{requests} requests in {out}")
        if args.client == "cordial" and (missing := refused_by_engine(f"{box}/data/cordial/profiles/default")):
            print("NOT COMPLETE: the engine refused the recorder's certificate for these, so they may be missing:",
                  *missing, sep="\n  ")
    finally:
        proxy.send_signal(signal.SIGTERM)
        proxy.wait()
        if not keep:
            shutil.rmtree(box, ignore_errors=True)


# ---------------------------------------------------------------- compare

def read_recording(label):
    try:
        with open(f"{CACHE}/{label}.jsonl") as lines:
            return [json.loads(line) for line in lines]
    except FileNotFoundError:
        sys.exit(f"there is no recording called {label} in {CACHE}")


def from_engine(line):
    """The engine marks its requests with headers no web page sends."""
    return bool({"playercount", "requester", "rbx-session-data"} & {k.lower() for k, _ in line["request"]})


def compare(args):
    both = [args.first, args.second]
    lines = [read_recording(label) for label in both]
    requests = [[r for r in side if r["kind"] == "request" and not (args.page and from_engine(r))] for side in lines]
    lower = lambda r: {k.lower(): v for k, v in r["request"]}

    print("User-Agents")
    for label, side in zip(both, requests):
        for agent, count in collections.Counter(lower(r).get("user-agent") for r in side).most_common():
            print(f"  {label}: x{count} {agent}")
    print("\nRequest headers, by how many requests carry them")
    counts = [collections.Counter(k for r in side for k in lower(r)) for side in requests]
    for key in sorted(counts[0] | counts[1]):
        print(f"  {counts[0][key]:5} {counts[1][key]:5}  {key}")

    print("\nTLS hellos")
    for label, side in zip(both, lines):
        hosts = collections.defaultdict(set)
        for hello in (line for line in side if line["kind"] == "tls"):
            # Without what changes between two hellos of one client: the order, which
            # browsers shuffle, padding, tickets and resumption.
            steady = sorted(set(hello["extensions"]) - {0, 21, 35, 41, 42})
            hosts[json.dumps({**hello, "extensions": steady, "kind": 0, "host": 0})].add(str(hello["host"]))
        for hello, names in hosts.items():
            print(f"  {label}: {len(names)} hosts, e.g. {', '.join(sorted(names)[:3])}")
            print(*(f"    {k}: {v}" for k, v in json.loads(hello).items() if k not in ("kind", "host")), sep="\n")
    refused = [{line["host"] for line in side if line["kind"] == "refused"} for side in lines]
    for label, hosts in zip(both, refused):
        if hosts:
            print(f"  {label} did not accept the recorder's certificate for: {', '.join(map(str, sorted(hosts, key=str)))}")

    print("\nRequests")
    places = [collections.defaultdict(list) for _ in both]
    for side, place in zip(requests, places):
        for r in side:
            place[r["method"], r["host"], r["path"]].append(r)
    for key in sorted(places[0].keys() | places[1].keys(), key=str):
        found = [place.get(key) for place in places]
        if None in found:
            print(f"  only in {both[found.index(None) ^ 1]} {' '.join(key)}")
            continue
        first, second = (side[0] for side in found)
        a, b = lower(first), lower(second)
        differs = [f"{k}: {a.get(k)} | {b.get(k)}" for k in sorted(a.keys() | b.keys())
                   if k != "user-agent" and a.get(k) != b.get(k)]
        if list(a) != list(b) and a.keys() == b.keys():
            differs.append("the same headers in another order")
        differs += [f"{part}: {json.dumps(first[part])[:400]} | {json.dumps(second[part])[:400]}"
                    for part in ("http", "query", "body") if first[part] != second[part]]
        statuses = [[r["status"] for r in side] for side in found]
        if statuses[0] != statuses[1]:
            differs.append(f"answers: {statuses[0]} | {statuses[1]}")
        print("\n      ".join([f"  {'differs' if differs else 'same   '} {' '.join(key)}", *differs]))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    rec = commands.add_parser("record", help="record one signed-out client")
    rec.add_argument("label")
    rec.add_argument("--client", choices=("cordial", "firefox", "chrome", "webkit"), default="cordial")
    rec.add_argument("--seconds", type=int, default=45)
    rec.add_argument("--url", default=LOGIN, help=f"the page to open (default: {LOGIN})")
    rec.add_argument("--web", action="store_true", help="open that page in Cordial's web window too")
    rec.add_argument("--program", help="the client to run (default: this checkout's cordial-run, or the installed one)")
    rec.add_argument("--build", help="folder with libroblox.so and base.apk (default: Cordial's newest)")
    rec.add_argument("--keep", action="store_true", help="keep the box: the client's log and profile, and the certificate's key")
    rec.set_defaults(run=record)
    cmp = commands.add_parser("compare", help="what differs between two recordings")
    cmp.add_argument("first")
    cmp.add_argument("second")
    cmp.add_argument("--page", action="store_true", help="leave out the requests Roblox's engine makes itself")
    cmp.set_defaults(run=compare)
    commands.add_parser("selfcheck", help="feed fake secrets through the redaction").set_defaults(run=None)
    if sys.argv[1:2] == ["_inside"]:
        return inside(json.loads(sys.argv[2]))
    args = parser.parse_args()
    if args.run:
        return args.run(args)
    leaks = self_check()
    print("\n".join(["LEAKED", *leaks]) if leaks else "no planted secret reached the output")
    return bool(leaks)


if __name__ == "__main__":
    sys.exit(main())
