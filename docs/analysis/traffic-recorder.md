# Recording what a client sends to Roblox

`tools/traffic_recorder.py` runs a signed-out client on a hidden screen, records
every request it makes to Roblox without the secrets in it, and compares two
recordings. It is for questions such as "does the web window send what Firefox
sends" or "did this change alter what the engine reports".

```bash
tools/traffic_recorder.py record cordial-login --web
tools/traffic_recorder.py record firefox-login --client firefox
tools/traffic_recorder.py compare cordial-login firefox-login --page
```

`--web` also opens the page, Roblox's login page unless `--url` says otherwise,
in Cordial's web window. `--page` leaves out what the engine sends itself.
`--client chrome` and `--client webkit` (WebKitGTK's own MiniBrowser, for telling
WebKitGTK apart from Cordial) work too. `record -h` has the rest.

It needs mitmproxy, bubblewrap, iproute2 and sway or KWin, a Roblox build in
Cordial's store, and `certutil` for Firefox. It has been run on Arch with KWin
only. Recordings go to
`~/.cache/cordial-traffic-recorder/`. Do not commit them.

## What a recording cannot show

**Roblox sees the recorder's connection, not the client's.** The TLS handshake
and the HTTP/2 settings that reach Roblox are mitmproxy's. A security check that
appears or stays away while recording therefore says nothing about the client.
The client's own TLS hello is written beside its requests, and can be compared.

It also does not show HTTP/3, game traffic, which is not HTTPS, or the content of
a body: only its key names, and the type and length of each value.

## What it does about secrets

- **Signed-out only.** Each run gets a new profile, which is deleted after it.
  There is no option to name another, and the real profiles, keyrings and browser
  profiles are hidden from the client. If a session cookie turns up anyway, the
  run stops and its recording is deleted.
- **Names, not values.** A value is kept only for the short list of headers in
  `SAFE_HEADERS`. For cookies, queries and bodies the names are kept, and a name
  that looks like a token is replaced by its length. That last part is a guess: a
  short token made only of letters can pass for a name, so read a recording
  before you share it.
- **A self-check before every recording.** Fake secrets go through the redaction
  in every place one can be, and nothing is recorded if one comes out.
  `tools/traffic_recorder.py selfcheck` runs it alone, and CI runs it with the
  other `tools/` tests.

## Two things that make a recording incomplete

- **The certificate flag comes late on a new profile.** The engine trusts only
  its built-in certificates until `DFFlagHttpUseEmbeddedCaCerts` is off. On a first
  launch about 30 requests fail before that (`TlsVerificationFail` in the engine's
  log). On the two launches after it none did, in two runs on 2026-12-25, but another
  profile still failed on its second launch. So the tool launches Cordial once
  without recording it. It then reads
  the engine's log of the recorded launch, and prints "NOT COMPLETE" with the
  addresses if any still failed.
- **Cordial fetches Roblox's settings with its own certificates.** It would refuse
  the recorder's, and the engine cannot start without them. The tool copies the
  settings you already have. Cordial fetches again when they are six hours old, and
  the copy counts as new, so the settings in a recording can be older than Roblox's
  current ones.
