# Development shortcuts.
#
# `just dev` starts the shell, which is what a user starts — the shell is the
# thing that finds a Roblox build, explains itself when there is not one, and
# launches the client. `just client` skips it and runs the engine directly,
# which is what a debugging session wants and nobody else does.

# What every package is built with, and so what `test` and `clippy` cover. A plain
# `cargo build` or `cargo test` has neither the web view nor VR.
shipped := "cordial-shell/webview,cordial-runtime/webview,cordial-runtime/vr"

_default:
    @just --list

# Reclaim disk: just clean [all]   (build artifacts only; never a profile or a cache of Roblox)
clean what="":
    #!/usr/bin/env bash
    set -euo pipefail
    # A full disk does not look like one here: cargo fails to write an rlib and the next build
    # reports `can't find crate for winnow`. Check `df` and delete a target directory before
    # reinstalling a toolchain.
    #
    # Deliberately not touched, however much space they hold:
    #   ~/.local/share/cordial/profiles/*   a user's saved sessions and identity
    #   ~/.cache/cordial-known-good/*       the last engine known to work, which matters while the
    #                                       updater has no fallback of its own (docs/NEXT.md U2)
    # Both are recoverable only by re-downloading or signing in again, and neither is a build
    # artifact.
    for d in target-distrobox target-toolbox target-nix target-jnitrace .flatpak-builder; do
        [ -e "$d" ] || continue
        printf '  %-18s %s\n' "$d" "$(du -sh "$d" 2>/dev/null | cut -f1)"
        rm -rf "$d"
    done
    # `target` last and only when asked: it is the host build, it is the biggest,
    # and losing it costs a full rebuild rather than the minute the others cost.
    if [ "{{ what }}" = "all" ] && [ -e target ]; then
        printf '  %-18s %s\n' "target" "$(du -sh target 2>/dev/null | cut -f1)"
        rm -rf target
    elif [ -e target ]; then
        echo "  target ($(du -sh target 2>/dev/null | cut -f1)) kept — 'just clean all' removes it too"
    fi
    df -h . | tail -1

# Build: just build [host|toolbox|distrobox|nix]  (Clang required; bionic will not build with GCC)
build where="host":
    #!/usr/bin/env bash
    set -euo pipefail
    # Each environment gets its own CARGO_TARGET_DIR: their toolchains and libraries differ, so a
    # shared target/ means a full rebuild on every switch at best, and a binary linked against one's
    # headers and the other's libraries at worst.
    #
    # A container-built binary runs on the host: distrobox shares the filesystem and the libraries
    # it needs are installed there, only the headers being missing.
    case "{{ where }}" in
      host)
        # No `cordial-runtime/vr`: it needs Boost's headers, which a host
        # build should not have to have. Add `--features cordial-runtime/vr`
        # to build Play in VR here.
        cargo build --release
        ;;
      distrobox)
        # The optional dependencies are the point: native/CMakeLists.txt silently omits the audio
        # backend without libpipewire-0.3, and the web views want webkitgtk6.0-devel, both of which
        # mean `dnf install` and a reboot on an immutable host. Superseded by `toolbox` above, which
        # pins the image and its dependencies. Kept because people already have a `my-distrobox`,
        # which builds with whatever that container carries.
        box="${CORDIAL_DISTROBOX:-my-distrobox}"
        # Not `grep -q`: it exits at the first match, SIGPIPEs `distrobox list`, and `set -o
        # pipefail` then reports a container that exists as missing.
        if ! distrobox list 2>/dev/null | grep "| $box " >/dev/null; then
            echo "no distrobox called '$box' (set CORDIAL_DISTROBOX to pick another)" >&2
            distrobox list 2>/dev/null >&2 || true
            exit 1
        fi
        # The `webview` features, for the reason `toolbox` below gives: without them the build
        # succeeds with no libwebkitgtk in it.
        # Its own sccache port and cache, as `toolbox` below explains.
        distrobox enter "$box" -- bash -lc \
          'SCCACHE_SERVER_PORT=4228 SCCACHE_DIR="$HOME/.cache/sccache-distrobox" CARGO_TARGET_DIR=target-distrobox cargo build --release --features cordial-shell/webview,cordial-runtime/webview,cordial-runtime/vr'
        echo "built into target-distrobox/release"
        ;;
      toolbox)
        # Cordial's own container, the recommended way to build, because `webkitgtk6.0-devel` and
        # the `libpipewire-0.3` headers (without which native/CMakeLists.txt omits the audio backend
        # in silence) need layering and a reboot on an immutable host.
        #
        # To create it:
        #   distrobox create --name cordial \
        #     --image registry.fedoraproject.org/fedora-toolbox:44 --yes
        #   distrobox enter cordial -- sudo dnf install -y \
        #     gtk4-devel libadwaita-devel webkitgtk6.0-devel pipewire-devel \
        #     clang cmake gcc-c++ pkgconf-pkg-config openssl-devel \
        #     wayland-devel vulkan-loader-devel libxkbcommon-devel \
        #     binutils llvm lld boost-devel librsvg2-tools patchelf
        #
        # binutils is not optional: clang arrives without `ar`, and CMake's static-library step then
        # fails with "Error running link command: no such file or directory".
        #
        # The last two are for packaging/appimage/build-appimage.sh. linuxdeploy's own patchelf
        # breaks libraries with a .relr.dyn section, and the AppImage then dies in the loader with
        # nothing printed.
        box="${CORDIAL_TOOLBOX:-cordial}"
        if ! distrobox list 2>/dev/null | grep "| $box " >/dev/null; then
            echo "no container called '$box' (set CORDIAL_TOOLBOX to pick another)" >&2
            echo "create it with the commands in this recipe's comment" >&2
            exit 1
        fi
        # Both crates' `webview` features, not only the shell's: with one, the caller is cfg'd out,
        # the linker drops `webview::open`, and the binary carries no libwebkitgtk at all. `readelf
        # -d target-toolbox/release/cordial-run | grep -i webkit` checks that it linked.
        #
        # A port and cache of its own for sccache: the container shares the host's network and
        # $HOME, so on the default port its compiles can run on a host server with the host's rustc
        # and clang.
        distrobox enter "$box" -- bash -lc \
          'SCCACHE_SERVER_PORT=4227 SCCACHE_DIR="$HOME/.cache/sccache-toolbox" CARGO_TARGET_DIR=target-toolbox cargo build --release --features cordial-shell/webview,cordial-runtime/webview,cordial-runtime/vr'
        echo "built into target-toolbox/release"
        ;;
      nix)
        nix develop --command bash -c \
          'CARGO_TARGET_DIR=target-nix cargo build --release --features cordial-runtime/vr'
        echo "built into target-nix/release"
        ;;
      *)
        echo "usage: just build [host|distrobox|nix]" >&2
        exit 1
        ;;
    esac

# Run the workspace tests with the shipped features, as CI does (needs WebKitGTK and Boost)
test:
    cargo test --workspace --features {{ shipped }}

# Clippy as CI runs it: any warning fails
clippy:
    cargo clippy --workspace --all-targets -- -D warnings
    cargo clippy --workspace --all-targets --features {{ shipped }} \
        -- -D warnings

# Format check, Clippy, build and test, the pre-pull-request gate
check: && clippy build test
    cargo fmt --all -- --check

# Start Cordial: just dev [--in host|toolbox|distrobox|nix] [--apk PATH] [--play]
dev *args:
    #!/usr/bin/env bash
    set -euo pipefail
    # A shebang recipe has its arguments substituted into the script text rather than passed as $@,
    # so without this `set --` it behaves as though given none.
    set -- {{ args }}
    apk="" env=host extra=()
    while [ $# -gt 0 ]; do
        case "$1" in
            --apk)   apk="${2:-}"; shift 2 ;;
            --apk=*) apk="${1#*=}"; shift ;;
            # `--in` rather than a positional, which would swallow `--apk` as its value.
            --in)    env="${2:-}"; shift 2 ;;
            --in=*)  env="${1#*=}"; shift ;;
            # Press Play on start, so a harness gets a running client without a human. It goes
            # through the window's own `win.launch` action.
            --play)  export CORDIAL_AUTOSTART=1; shift ;;
            *)       extra+=("$1"); shift ;;
        esac
    done
    just build "$env"
    # Each build environment has its own target directory. Assuming ./target would silently run a
    # stale host binary after `just build distrobox`.
    case "$env" in
      host)      bindir=target/release ;;
      toolbox)   bindir=target-toolbox/release ;;
      distrobox) bindir=target-distrobox/release ;;
      nix)       bindir=target-nix/release ;;
      *)         echo "usage: just dev [--in host|toolbox|distrobox|nix] [--apk PATH]" >&2; exit 1 ;;
    esac
    if [ ! -x "$bindir/cordial-shell" ]; then
        echo "no cordial-shell in $bindir — did 'just build $env' succeed?" >&2
        exit 1
    fi
    # Deliberately no check that the APK exists and no advice about how to get
    # one. Finding a build, and explaining what to do when there is not one, is
    # the shell's job — it is what the user actually sees, and a second copy of
    # that message here would drift out of step with it.
    if [ -n "$apk" ]; then
        export CORDIAL_APK="$apk"
    fi
    # The development control surface, on by default for `just dev`: it costs a socket in the
    # profile directory until something connects. CORDIAL_DEV_CONTROL=0 turns it off.
    #
    # Exported rather than passed as a flag because the shell launches the client as a child, which
    # inherits the environment (`launch.rs` adds to it rather than clearing it).
    export CORDIAL_DEV_CONTROL="${CORDIAL_DEV_CONTROL:-1}"
    if [ "$CORDIAL_DEV_CONTROL" != 0 ]; then
        echo "dev control on; attach with: just mcp" >&2
    fi
    # Built-in plugins from the source tree. `system_plugin_dir` otherwise looks only where
    # packaging scripts install them, so changing a line of one would mean a full package build.
    export CORDIAL_SYSTEM_PLUGIN_DIR="${CORDIAL_SYSTEM_PLUGIN_DIR:-$PWD/plugins}"
    echo "built-in plugins from $CORDIAL_SYSTEM_PLUGIN_DIR" >&2
    exec "./$bindir/cordial-shell" ${extra+"${extra[@]}"}

# Run the engine directly: just client [--in host|distrobox|nix] [--apk PATH] [--run SECS]
client *args:
    #!/usr/bin/env bash
    set -euo pipefail
    set -- {{ args }}
    apk="" lib="" run="600" env=host x11=0 extra=()
    # `--apk` and `--lib-dir` are spelled the way cordial-run spells them: this
    # recipe exists to stop people assembling that command by hand, not to teach
    # a second vocabulary for it. Anything unrecognised passes straight through,
    # so --dump-classes and friends still work.
    while [ $# -gt 0 ]; do
        case "$1" in
            --apk)       apk="${2:-}"; shift 2 ;;
            --apk=*)     apk="${1#*=}"; shift ;;
            --lib-dir)   lib="${2:-}"; shift 2 ;;
            --lib-dir=*) lib="${1#*=}"; shift ;;
            --run)       run="${2:-}"; shift 2 ;;
            --run=*)     run="${1#*=}"; shift ;;
            --in)        env="${2:-}"; shift 2 ;;
            --in=*)      env="${1#*=}"; shift ;;
            --x11)       x11=1; shift ;;
            *)           extra+=("$1"); shift ;;
        esac
    done
    # `backend()` prefers Wayland whenever a compositor is usable (ADR-011), so leaving a variable
    # unset does not select X11: only CORDIAL_X11 forces it.
    if [ "${x11:-0}" = 1 ]; then
        export CORDIAL_X11=1
    fi
    # The host's Android ABI as the APK's `lib/` directory spells it, mirroring
    # `cordial_update::apk::HOST_ABI`. Play's split file names spell arm64 with an underscore
    # instead (`cordial_update::install::SPLIT_APK`), which is why the split is found by glob below.
    case "$(uname -m)" in
        x86_64)  abi_dir=x86_64 ;;
        aarch64) abi_dir=arm64-v8a ;;
        *) echo "unsupported host architecture $(uname -m); Cordial runs only Roblox's own x86-64 or arm64-v8a Android build" >&2; exit 1 ;;
    esac
    # Cordial ships no Roblox build. Sober downloads the same official Android
    # one this runtime loads, so checking there first means a debugging run needs
    # no arguments. The shell says all this properly to a user who has neither.
    sober_apk="$HOME/.var/app/org.vinegarhq.Sober/data/sober/packages/$abi_dir/com.roblox.client/base.apk"
    if [ -z "$apk" ] && [ -f "$sober_apk" ]; then
        apk="$sober_apk"
        echo "using the build Sober downloaded: $apk"
    fi
    if [ -z "$apk" ] || [ ! -f "$apk" ]; then
        [ -n "$apk" ] && echo "no APK at $apk" >&2
        echo "usage: just client --apk /path/to/base.apk    (or run \`just dev\`, which explains how to get one)" >&2
        exit 1
    fi
    [ -n "$lib" ] || lib="$(dirname "$apk")/lib/$abi_dir"
    if [ ! -f "$lib/libroblox.so" ]; then
        # Nothing unpacked, so unpack it. On a split build the engine is in
        # split_config.<abi>.apk rather than base.apk, so try the APK given and
        # then its siblings instead of asserting which one holds it.
        cache="${XDG_CACHE_HOME:-$HOME/.cache}/cordial/lib/$abi_dir"
        # Re-extract when the source APK changes, or a new Roblox build runs the old cached engine
        # against the new assets. The extracted file's mtime cannot be used: zip preserves the
        # stored one (1981).
        stamp="$cache/.from"
        want="$(stat -c '%s %Y %n' "$apk" 2>/dev/null)"
        if [ -f "$cache/libroblox.so" ] && [ "$(cat "$stamp" 2>/dev/null)" != "$want" ]; then
            echo "the APK changed since libroblox.so was extracted; re-extracting"
            # The cache is usually a symlink into a kept build (ADR-033), and deleting through it
            # would overwrite that build. Unlink it instead; the shell keys the new extraction next
            # launch.
            if [ -L "$cache" ]; then rm -f "$cache"; else rm -f "$cache/libroblox.so"; fi
        fi
        if [ ! -f "$cache/libroblox.so" ]; then
            mkdir -p "$cache"
            for candidate in "$apk" "$(dirname "$apk")"/split_config*.apk; do
                [ -f "$candidate" ] || continue
                if unzip -o -j -q "$candidate" "lib/$abi_dir/libroblox.so" -d "$cache" 2>/dev/null \
                   && [ -f "$cache/libroblox.so" ]; then
                    printf '%s' "$want" > "$stamp"
                    echo "extracted libroblox.so from $(basename "$candidate") into $cache"
                    break
                fi
            done
        fi
        lib="$cache"
    fi
    if [ ! -f "$lib/libroblox.so" ]; then
        echo "no libroblox.so in $apk, its split_config siblings, or $lib" >&2
        echo "pass --lib-dir if the engine lives somewhere else" >&2
        exit 1
    fi
    just build "$env"
    # Whichever environment built it, run that one. Defaulting to ./target here
    # would silently run a stale host binary after a container build.
    case "$env" in
      host)      bindir=target/release ;;
      toolbox)   bindir=target-toolbox/release ;;
      distrobox) bindir=target-distrobox/release ;;
      nix)       bindir=target-nix/release ;;
      *)         echo "usage: just client [--in host|distrobox|nix] ..." >&2; exit 1 ;;
    esac
    if [ ! -x "$bindir/cordial-run" ]; then
        echo "no cordial-run in $bindir — did 'just build $env' succeed?" >&2
        exit 1
    fi
    # On for the same reason as in `just dev`: this recipe exists to be poked at.
    export CORDIAL_DEV_CONTROL="${CORDIAL_DEV_CONTROL:-1}"
    if [ "$CORDIAL_DEV_CONTROL" != 0 ]; then
        echo "dev control on; attach with: just mcp" >&2
    fi
    # Built-in plugins from the source tree, as in `just dev` above; a plugin that loads under one
    # recipe and not the other is a difference nobody would suspect.
    export CORDIAL_SYSTEM_PLUGIN_DIR="${CORDIAL_SYSTEM_PLUGIN_DIR:-$PWD/plugins}"
    # A long default timer: a run that ends while somebody is reading the screen looks like a crash.
    exec "./$bindir/cordial-run" \
        --lib-dir "$lib" --apk "$apk" \
        --host-libc --game-activity --run "$run" ${extra+"${extra[@]}"}

# Put the app icons where a development build can actually resolve them: just icons
icons:
    #!/usr/bin/env bash
    set -euo pipefail
    # A `just dev` build installs nothing, and on Wayland the compositor resolves a window's icon by
    # name through the icon theme, so the names have to be on disk. Both go in, because a name that
    # resolves to nothing gives a blank window in the switcher.
    dest="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/scalable/apps"
    mkdir -p "$dest"
    cp packaging/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.svg "$dest/"
    cp packaging/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.Frostbite.svg "$dest/"
    # Harmless if absent, and GTK re-reads scalable icons without it anyway.
    gtk-update-icon-cache -q -t -f "$(dirname "$(dirname "$dest")")" 2>/dev/null || true
    echo "installed both icons into $dest"

# Attach the development MCP to whichever running client has a control socket
mcp *args:
    #!/usr/bin/env bash
    set -euo pipefail
    # Speaks MCP on stdin/stdout, so this is what an agent's MCP configuration
    # runs rather than something to type at a prompt. Register it once with
    #
    #     claude mcp add cordial -- just mcp
    #
    # It finds the socket itself rather than being told where it is: the most
    # recently bound devctl.sock wins, so it lands on whichever client was
    # started last, whether that was `just dev`, `just client`, or a bare
    # cordial-run with CORDIAL_DEV_CONTROL=1. There is no pid to look up either
    # -- the debugger tools ask the client for its own over the socket.
    #
    # XDG_DATA_HOME is honoured because AGENTS.md asks agents to set it so
    # parallel runs do not collide on one profile lock, and such a run puts its
    # profile somewhere else entirely.
    root="${XDG_DATA_HOME:-$HOME/.local/share}/cordial"
    exec python3 tools/cordial-mcp.py --profile-root "$root" {{ args }}

# `just client` with text-entry tracing, which is the one wanted most often
client-text *args:
    @CORDIAL_LOG=info,engine=debug,input::text=trace just client {{ args }}

# What a new APK needs that the stub table lacks: just symbols DIR
symbols lib_dir:
    #!/usr/bin/env bash
    set -euo pipefail
    # AGENTS.md explains why one missing *data* symbol stops the whole client at
    # load time rather than at first use.
    new=$(mktemp) old=$(mktemp)
    trap 'rm -f "$new" "$old"' EXIT
    readelf --dyn-syms -W {{ quote(lib_dir) }}/libroblox.so \
      | awk '$7=="UND" {print $8}' | sed 's/@.*//' | sort -u > "$new"
    cut -f2 docs/analysis/undefined-symbols.tsv | sort -u > "$old"
    comm -23 "$new" "$old"

# Pull vinegarhq/sober's issue tracker into a local, triage-searchable corpus (ADR-017)
sober-corpus-fetch:
    deno run \
      --allow-net=api.github.com \
      --allow-env=GITHUB_TOKEN,GH_TOKEN \
      --allow-run=gh \
      --allow-read=tools/sober-corpus/data \
      --allow-write=tools/sober-corpus/data \
      tools/sober-corpus/fetch.ts

# Derive the triage set (problem + maintainer resolution) from the raw corpus
sober-corpus-derive:
    deno run \
      --allow-read=tools/sober-corpus/data \
      --allow-write=tools/sober-corpus/data \
      tools/sober-corpus/derive.ts

# Refresh po/*.po after changing text the launcher shows (po/README.md). Needs gettext 0.24 or newer.
translations:
    #!/usr/bin/env bash
    set -euo pipefail
    pot=$(mktemp)
    trap 'rm -f "$pot"' EXIT
    git grep -lzE '\b(tr|trn|noop)\(' -- 'crates/*.rs' ':!crates/cordial-host-core/src/i18n.rs' | xargs -0 xgettext --language=Rust --from-code=UTF-8 \
        --keyword --keyword=tr --keyword=trn:1,2 --keyword=noop --no-location --sort-by-file \
        --package-name=Cordial --msgid-bugs-address=https://github.com/luohoa97/cordial/issues -o "$pot"
    for po in po/*.po; do
        msgmerge --quiet --update --backup=none --no-fuzzy-matching "$po" "$pot"
        # Prints how much is left. An untranslated text is shown in English.
        printf '%s: ' "$po"
        msgfmt --check --statistics -o /dev/null "$po"
    done
