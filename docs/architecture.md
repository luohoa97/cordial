# How Cordial works

<!-- description: A map of Cordial's parts, and the rules that shape how it answers the Roblox engine. -->
<!-- icon: diagram-project -->

> [!NOTE]
> This is a map of the tree as it stands, not a specification. Where it and an
> ADR disagree, the ADR is the decision and this page is out of date; say so and
> fix it.

```mermaid
flowchart TB
    you([You]):::u --> shell

    subgraph desk["Your Linux desktop"]
      direction TB
      shell["<b>cordial-shell</b> — the launcher<br/>GTK4 · libadwaita<br/>profiles · settings · updates · roblox:// links"]
      broker["<b>Capability broker</b><br/>presence.set · notify.send · url.open · events.*<br/><i>payloads and effects, never sockets</i>"]
      plugins["<b>Plugins</b><br/>TypeScript on Deno<br/>zero permissions + bwrap sandbox"]
    end

    shell <--> broker
    broker <--> plugins

    shell -- "spawns sibling binary with<br/>--lib-dir --apk --profile --host-libc<br/>--game-activity, and hands over the flock" --> linker

    subgraph run["cordial-run — one process = one instance = one window"]
      direction TB
      linker["<b>Ported AOSP bionic linker</b><br/>maps libroblox.so, walks DT_NEEDED"]
      symtab["<b>Symbol table</b><br/>13 virtual libraries, ~650 symbols<br/>≈99 cordial · ≈502 host glibc · 49 honest stubs"]
      jnivm["<b>libjnivm</b><br/>stands in for Android's ART"]
      fw["<b>Framework layer</b><br/>GameActivity · ANativeWindow · AAssetManager<br/>input · clipboard · accessibility · OpenSL ES"]
      engine["<b>libroblox.so</b><br/>Roblox's official Android engine<br/><i>downloaded on first run — Cordial ships none</i>"]
    end

    linker -- "dlopen" --> engine
    engine -- "libc / EGL / GLES calls" --> symtab
    engine -- "JNI_OnLoad, Java calls" --> jnivm
    symtab --> fw
    jnivm --> fw

    subgraph os["Host"]
      wl["Wayland<br/>xdg_shell · EGL · text-input-v3"]
      gpu["Vulkan or GLES2<br/><i>dlopen'd — the engine imports<br/>zero vk symbols, 91 EGL/GL</i>"]
      pw["PipeWire"]
      dbus["D-Bus<br/>secrets · NetworkManager · AT-SPI · GameMode"]
    end

    fw --> wl & gpu & pw & dbus
    shell --> dbus

    classDef u fill:none,stroke:none
```

## The parts

| Part | What it is |
|---|---|
| **`cordial-shell`** | The launcher: GTK4 and libadwaita. Profiles, settings, updates, `roblox://` links |
| **Capability broker** | Holds plugin permissions and performs the effects: `presence.set`, `notify.send`, `url.open`, `events.*`. Payloads and effects, never sockets |
| **Plugins** | TypeScript on Deno, with zero permissions and a `bwrap` sandbox |
| **`cordial-run`** | One process, one instance, one window. Holds the engine and everything that answers it |
| **`cordial-host-core`** | The library both programs use for profiles, secrets, the network gate and the version stamp. No GTK |
| **`cordial-window`** | The GTK library both programs use for the window, the text editors and the web view. `cordial-run` does not link the launcher ([ADR-055](adr/ADR-055-the-launcher-and-the-runtime-are-two-programs.md)) |
| **Ported AOSP bionic linker** | Maps `libroblox.so` and walks `DT_NEEDED` |
| **Symbol table** | 13 virtual libraries, about 650 symbols, answering every name the engine imports |
| **libjnivm** | Stands in for Android's ART |
| **Framework layer** | GameActivity, ANativeWindow, AAssetManager, input, clipboard, accessibility, OpenSL ES |
| **`libroblox.so`** | Roblox's official Android engine, x86-64 or ARM64. Downloaded on first run; Cordial ships none |

The shell spawns `cordial-run` as a sibling binary with `--lib-dir --apk
--profile --host-libc --game-activity`, and hands over the profile's `flock`.

## The crates

"Shell" in a crate or file name means the launcher. Each line ends with where to
start reading.

**Programs**

| Crate | What it is for | Start at |
|---|---|---|
| `cordial-shell` | The launcher window, its settings and starting a game | `src/main.rs`, then `src/window.rs` |
| `cordial-runtime` | `cordial-run`: loads the Android engine and answers everything it asks for | `src/bin/cordial-run/main.rs`, then `src/android/mod.rs` |
| `cordial-rosemary` | Plays Roblox's macOS client through Rosemary instead | `src/main.rs` |
| `cordial-session` | Sits between the launcher and a Rosemary game, runs its plugins and keeps its output | `src/supervise.rs` |

**The engine's side**

| Crate | What it is for | Start at |
|---|---|---|
| `cordial-native` | Rust bindings to all of `native/`: the bionic linker, the Java classes, the activity | `src/lib.rs`, `src/game_activity/mod.rs` |
| `cordial-guest` | Runs arm64 code on x86-64, for the Quest build in VR | `src/jit.rs` |

**The launcher and a game talking to each other**

| Crate | What it is for | Start at |
|---|---|---|
| `cordial-protocol` | The messages of `cordial.runtime/1`, and its conformance tests | `README.md`, `src/msg.rs` |
| `cordial-protocol-runtime` | The game's end of that protocol, shared by both runtimes | `src/lib.rs` |
| `cordial-protocol-launcher` | The launcher's end of it | `src/lib.rs` |

**Shared by the programs**

| Crate | What it is for | Start at |
|---|---|---|
| `cordial-host-core` | Profiles, sign-ins, the VPN gate and what the graphics card needs. No GTK | `src/profile.rs` |
| `cordial-window` | The GTK window a game runs in, its text editors and its web windows | `src/host_window.rs` |
| `cordial-window-policy` | Window decisions every runtime must make the same way | `src/lib.rs` |
| `cordial-webview-core` | Web window decisions every runtime must make the same way | `src/lib.rs` |
| `cordial-update` | Downloads, checks and stores Roblox builds and Rosemary | `src/store.rs` |
| `cordial-log` | The log format and the `CORDIAL_LOG` filter | `src/lib.rs` |
| `cordial-bus` | D-Bus calls from code that is not async | `src/lib.rs` |
| `cordial-autostart` | Starting Cordial at login | `src/lib.rs` |

**Plugins**

| Crate | What it is for | Start at |
|---|---|---|
| `cordial-plugins` | Manifests, permissions, the sandbox and starting a plugin's process | `src/host.rs` |
| `cordial-plugin-host` | Answers a running plugin's calls with Cordial's real state | `src/dispatch.rs` |

## Rules that shape it

**Nothing points into the engine.** `libroblox.so` is mapped, relocated and
called, and that is all. Every arrow touching it points outward: the engine asks,
Cordial answers. There is no hooking, patching or injected script environment;
those are absent from the API, not disabled, so a fork has no primitive to
re-enable
([ADR-001](adr/ADR-001-in-process-hooking.md),
[ADR-003](adr/ADR-003-plugin-isolation.md)).

**Plugins never reach the engine side.** They talk to the broker, which holds the
permission and performs the effect; `presence.set` takes a presence structure and
Cordial owns the Discord socket
([ADR-007](adr/ADR-007-host-resources-are-brokered.md)). The `bwrap` layer under
Deno can only subtract
([ADR-018](adr/ADR-018-plugin-sub-sandboxing.md)).

**One process is one window is one profile.** A profile is storage; an instance
is a window. Several clients may run at once, but two on one profile are refused,
because two processes writing one `appData` and one cookie store corrupt Roblox's
storage ([ADR-012](adr/ADR-012-profiles-and-instances.md)).

**The engine's network stack is not touched.** Cordial does not proxy, inspect or
rewrite it: Roblox's cURL talks to Roblox directly, and `RtcIoRna`, the real-time
game transport, is not HTTP at all. That is why there is no `http_proxy`-shaped
setting and the per-profile VPN gate is a launch gate rather than a tunnel
([ADR-016](adr/ADR-016-per-profile-network-egress.md)).

## How the engine is answered

Every name the engine imports resolves one of three ways. The split is printed at
startup (about 99 Cordial, 502 host glibc, 49 stubs), so it can be checked
rather than assumed.

| Route | Meaning |
|---|---|
| **cordial** | Cordial implements it, because Android's version does something Linux's does not |
| **host** | Forwarded straight to the host's glibc (`--host-libc`) |
| **stub** | Not implemented, and it **reports failure** rather than faking success |

A stub that returns success sends the engine off on an answer that is not true,
and it fails somewhere unrelated. `native/opensles.cpp` returns
`SL_RESULT_FEATURE_UNSUPPORTED` instead of a dead engine object; that is the
pattern.

**The renderer is chosen by absence.** The engine imports zero Vulkan symbols and
91 EGL/GL ones, and picks its backend with `dlopen` at run time. Selecting GLES
means withholding the virtual `libvulkan` soname; there is no flag for it.
`FStringDebugGraphicsPreferredBackend` was measured to be inert and the code that
set it was deleted.
