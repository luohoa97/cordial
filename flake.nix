{
  # A shell that can build Cordial, and a package output that installs it.
  #
  # The devShell exists because the build compiles different code depending on what is installed
  # (`native/CMakeLists.txt` omits the audio backend without libpipewire-0.3 and libspa-0.2), so two
  # people on one commit can get different binaries. It also avoids layering onto the host of an
  # immutable distribution.
  #
  # `packages.default` / `packages.cordial` below is an installable Cordial for Nix, beside the
  # other packaging formats. It builds on x86_64-linux and games launch from it; `cargo test` is
  # skipped (see `doCheck`).
  #
  # Out of scope: Roblox. Cordial ships no Roblox code, so you supply an APK yourself
  # (CONTRIBUTING.md).

  inputs = {
    self.submodules = true;
    nixpkgs.url = "https://channels.nixos.org/nixos-unstable/nixexprs.tar.zst";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils }:
    # Linux only: `eachDefaultSystem` also evaluates x86_64-darwin, which nixpkgs 26.11 throws on,
    # failing every `nix build` and `nix develop` at evaluation.
    flake-utils.lib.eachSystem [ "x86_64-linux" "aarch64-linux" ] (system:
      let
        pkgs = import nixpkgs { inherit system; };
        lib = pkgs.lib;

        # Cordial loads Roblox's Android build with no emulation (docs/multiarch.md), so the package
        # and app outputs are gated to x86_64 and other systems get `{}`. The devShell is not gated,
        # since it only builds the tree.
        isPackageableSystem = system == "x86_64-linux";

        cordial = pkgs.rustPlatform.buildRustPackage rec {
          pname = "cordial";
          # Read from Cargo.toml so it cannot drift from the workspace.
          version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;

          # The working tree as `git ls-files` sees it.
          #
          # `crates/cordial-native/build.rs` panics without the submodules under `third_party/`.
          # `inputs.self.submodules = true` fetches them only through a Git fetcher: a `github:`
          # reference is a tarball and ignores it silently, so use
          # `git+https://github.com/luohoa97/cordial`. A local checkout needs `git submodule update
          # --init --recursive`.
          src =
            if builtins.pathExists ./third_party/mcpelauncher-linker/bionic/linker/linker.cpp
            then self
            else throw ''
              Cordial's git submodules are missing from this source.
              Use git+https://github.com/luohoa97/cordial rather than github:luohoa97/cordial,
              or in a checkout run: git submodule update --init --recursive'';

          # The committed lockfile, not a `cargoHash` (which a nixpkgs submission would need).
          # Cargo.lock has no git dependencies, so there is no `outputHashes` to keep in step.
          # packaging/cargo-sources.json is Flatpak's separate vendoring and updating one does not
          # update the other.
          cargoLock.lockFile = ./Cargo.lock;

          # Bionic does not build with GCC (native/CMakeLists.txt refuses non-Clang), and
          # `crates/cordial-native/build.rs` passes the literal names `clang`/`clang++` to CMake,
          # which `clangStdenv` alone does not guarantee are on PATH, so `clang` is also listed
          # below.
          stdenv = pkgs.clangStdenv;

          nativeBuildInputs = with pkgs; [
            clang
            cmake
            gettext
            pkg-config
            wrapGAppsHook4
          ];

          # No `libclang`: nothing in this workspace runs bindgen, the C bindings are hand-written
          # `extern "C"` declarations.
          buildInputs = with pkgs; [
            # gtk4-sys and libadwaita-sys link the system libraries, so these are needed to link,
            # not only to run (ADR-011, ADR-002). The workspace's floor is GTK 4.12 and libadwaita
            # 1.5.
            gtk4
            libadwaita
            glib
            gdk-pixbuf
            cairo
            pango
            graphene
            wayland
            libxkbcommon

            # `org.gnome.desktop.interface`'s `color-scheme` key, read by
            # `cordial-shell/src/lib.rs` to follow the system dark-mode
            # setting. Degrades gracefully without it —
            # `gio::SettingsSchemaSource::lookup` returning `None` is checked
            # before the read — so this is a quality-of-life addition rather
            # than a hard requirement, unlike everything else in this list.
            gsettings-desktop-schemas

            # Not optional here, unlike in the devShell: a packaged build must not silently lose the
            # audio backend or the web view. These supply the headers `native/CMakeLists.txt` looks
            # for.
            pipewire
            webkitgtk_6_0

            # GIO's TLS backend, which the web view loads at run time.
            glib-networking

            # Headers only, as for pipewire: without them native/CMakeLists.txt compiles the
            # "unavailable" arm of the ALSA and PulseAudio backends. The libraries are dlopen'd, so
            # the run-time path needs them too (see `preFixup`).
            alsa-lib
            libpulseaudio

            # `-lz` on cordial-native's native link line
            # (`cargo:rustc-link-lib=dylib=z`); glibc does not bundle zlib.
            zlib

            # Headers only, for dynarmic (crates/cordial-guest, the VR
            # mode's translator, behind `cordial-runtime/vr` below), which
            # find_package()s Boost.
            boost
          ];

          # Both crates' `webview` features: with only the shell's, the caller in `cordial-runtime`
          # is cfg'd out, the linker drops `webview::open`, and the build links no WebKitGTK with no
          # error.
          #
          # `buildFeatures`, not `cargoBuildFeatures`, which nixpkgs silently overwrites with it.
          # The `readelf` check in `postInstall` catches that.
          buildFeatures = [ "cordial-shell/webview" "cordial-runtime/webview" "cordial-runtime/vr" ];

          # `cargo test --workspace` is not run here: the Nix sandbox has no session bus or display,
          # which some tests need (packaging/rpm/cordial.spec's `%check` skips them by name). Run it
          # inside `nix develop`.
          doCheck = false;

          # The build does not reach the network, and fetches no Roblox code.

          CORDIAL_GIT_SHA =
            # Best-effort provenance, never the version (see
            # crates/cordial-host-core/src/version.rs). `self.rev`/`self.shortRev` exist for a clean
            # git commit, `self.dirtyShortRev` for a dirty tree; a source tarball has neither, and
            # `""` reads as no commit.
            self.shortRev or self.dirtyShortRev or "";

          # `wrapGAppsHook4` wraps the GTK/GLib environment itself. It does not cover what is
          # dlopen'd (the Vulkan loader, the three audio backends), which gets no RPATH, so those
          # are appended to `LD_LIBRARY_PATH` through `gappsWrapperArgs`.
          #
          # `deno` goes on `PATH` because plugins are Deno programs (ADR-008) and Cordial bundles no
          # runtime, so without it every plugin fails to spawn.
          preFixup = ''
            gappsWrapperArgs+=(
              --prefix LD_LIBRARY_PATH : "${lib.makeLibraryPath (with pkgs; [
                vulkan-loader
                pipewire
                libpulseaudio
                alsa-lib
              ])}"
              --prefix PATH : "${lib.makeBinPath [ pkgs.deno ]}"
            )
          '';

          postInstall = ''
            # `cordial` as well as `cordial-shell`, as in the other packages. `cordial-run` gets no
            # alias: it is not run by hand.
            ln -sf cordial-shell "$out/bin/cordial"

            # Tripwire, the same one packaging/aur/cordial/PKGBUILD has: the
            # failure it guards against builds cleanly and links nothing.
            # Not `grep -q`: it quits at the match, and under `pipefail` a
            # readelf still writing then fails a good build.
            readelf -d "$out/bin/cordial-run" | grep -i webkit >/dev/null || {
              echo "error: cordial-run linked no WebKitGTK; the webview features did not take" >&2
              exit 1
            }

            # First-party plugins: `system_plugin_dir` looks only in a packaged location, so without
            # this Settings lists no built-in plugins.
            for plugin in plugins/*/; do
              id=$(basename "$plugin")
              [ -f "$plugin/plugin.json" ] || continue
              install -Dm644 -t "$out/share/cordial/plugins/$id" "$plugin"*
            done

            install -Dm644 packaging/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.svg \
              "$out/share/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.svg"
            # Frostbite, the holiday name in crates/cordial-host-core/src/branding.rs, installed
            # unconditionally or the name resolves to nothing on the day.
            install -Dm644 packaging/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.Frostbite.svg \
              "$out/share/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.Frostbite.svg"
            install -Dm644 packaging/io.github.luohoa97.Cordial.desktop \
              "$out/share/applications/io.github.luohoa97.Cordial.desktop"
            install -Dm644 packaging/io.github.luohoa97.Cordial.metainfo.xml \
              "$out/share/metainfo/io.github.luohoa97.Cordial.metainfo.xml"
            bash packaging/install-translations.sh "$out"

            # MIT requires its notice with the binary and Apache-2.0 section 4(d) requires NOTICE
            # with derivative works.
            install -Dm644 LICENSE "$out/share/licenses/cordial/LICENSE"
            install -Dm644 THIRD-PARTY-NOTICES.md "$out/share/licenses/cordial/THIRD-PARTY-NOTICES.md"
            install -Dm644 NOTICE "$out/share/licenses/cordial/NOTICE"
            install -Dm644 third_party/libbadcpu/LICENSE.upstream \
              "$out/share/licenses/cordial/libbadcpu-MIT.txt"
            install -Dm644 third_party/mcpelauncher-linker/LICENSE \
              "$out/share/licenses/cordial/mcpelauncher-linker-MIT.txt"
            install -Dm644 third_party/mcpelauncher-linker/core/NOTICE \
              "$out/share/licenses/cordial/aosp-NOTICE.txt"
            install -Dm644 third_party/libjnivm/LICENSE \
              "$out/share/licenses/cordial/libjnivm-MIT.txt"
            install -Dm644 third_party/mocktail-webview/LICENSE \
              "$out/share/licenses/cordial/mocktail-webview-Apache-2.0.txt"
            # dynarmic and its compiled-in externals, the VR translator.
            install -Dm644 third_party/dynarmic/LICENSE.txt \
              "$out/share/licenses/cordial/dynarmic-0BSD.txt"
            install -Dm644 third_party/dynarmic/externals/fmt/LICENSE \
              "$out/share/licenses/cordial/fmt-MIT.txt"
            install -Dm644 third_party/dynarmic/externals/mcl/LICENSE \
              "$out/share/licenses/cordial/mcl-MIT.txt"
            install -Dm644 third_party/dynarmic/externals/robin-map/LICENSE \
              "$out/share/licenses/cordial/robin-map-MIT.txt"
            install -Dm644 third_party/dynarmic/externals/xbyak/COPYRIGHT \
              "$out/share/licenses/cordial/xbyak-BSD-3-Clause.txt"
            install -Dm644 third_party/dynarmic/externals/zydis/LICENSE \
              "$out/share/licenses/cordial/zydis-MIT.txt"
            install -Dm644 third_party/dynarmic/externals/zycore/LICENSE \
              "$out/share/licenses/cordial/zycore-MIT.txt"
          '';

          meta = {
            description = "Run Roblox natively on Linux -- you supply the Roblox build, none is shipped";
            homepage = "https://github.com/luohoa97/cordial";
            license = lib.licenses.gpl3Plus;
            mainProgram = "cordial-shell";
            # x86_64 only: see `isPackageableSystem` above.
            platforms = [ "x86_64-linux" ];
          };
        };
      in
      {
        devShells.default = pkgs.mkShell {
          # Clang, not GCC, and this is not a preference: the vendored AOSP
          # bionic linker does not build with GCC at all.
          stdenv = pkgs.clangStdenv;

          nativeBuildInputs = with pkgs; [
            clang
            cmake
            pkg-config
            rustfmt
            clippy
            rustc
            cargo
            just
          ];

          buildInputs = with pkgs; [
            # gtk4-sys and libadwaita-sys link against the system libraries
            # rather than vendoring them, so these have to be present to link
            # at all, not merely to run. ADR-011 and ADR-002.
            gtk4
            libadwaita
            glib
            gdk-pixbuf
            cairo
            pango
            graphene
            wayland
            libxkbcommon

            # Optional at build time, and that is exactly the problem this
            # shell solves: without them the tree still compiles, it just
            # silently loses the audio backend and the web views. Including
            # them means everyone builds the same Cordial.
            pipewire
            webkitgtk_6_0

            # dynarmic's Boost headers, and lld and llvm for
            # cordial-guest's arm64 test image.
            boost
            lld
            llvm
          ];

          shellHook = ''
            echo "cordial: clang $(clang --version | head -1 | grep -o '[0-9.]*' | head -1), rust $(rustc --version | cut -d' ' -f2)"
            echo "  pipewire  $(pkg-config --modversion libpipewire-0.3 2>/dev/null || echo MISSING)"
            echo "  webkitgtk $(pkg-config --modversion webkitgtk-6.0 2>/dev/null || echo MISSING)"
            echo "  gtk4      $(pkg-config --modversion gtk4 2>/dev/null || echo MISSING)"
            echo "  libadwaita $(pkg-config --modversion libadwaita-1 2>/dev/null || echo MISSING)"
            echo
            echo "This shell builds Cordial. Run it on the host: just dev"
          '';
        };
      }
      // lib.optionalAttrs isPackageableSystem {
        packages.default = cordial;
        packages.cordial = cordial;

        apps.default = {
          type = "app";
          program = "${cordial}/bin/cordial-shell";
        };
      });
}
