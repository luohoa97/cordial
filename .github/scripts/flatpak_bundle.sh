#!/bin/bash
# flatpak.yml's "Build a single-file bundle": cuts it from this leg's `repo`.
set -euo pipefail
ref="${GITHUB_REF_NAME:-main}"
# Pull-request refs such as 49/merge must not become directories.
ref="${ref//\//-}"
# Arch-suffixed since this leg is one of two now: without it the
# x86_64 and aarch64 legs would both write "Cordial-${ref}.flatpak"
# and the second upload-artifact call below would collide with the
# first.
out="Cordial-${ref}-${ARCH}.flatpak"
# --arch named explicitly rather than left to build-bundle's own
# default (the host's `uname -m`, which happens to already be
# right here) -- this step runs on the same architecture it is
# bundling for by construction, but naming it removes the "happens
# to be" from that sentence.
branch=master
args=()
if [ "$GITHUB_REF_TYPE" = tag ] && [ "${SIGNING}" = true ]; then
  branch=stable
  home="${GPG_HOME}"
  key="${GPG_KEY_ID}"
  # Dated by the tagged commit. The remote's `stable` is a separate
  # commit made in another run, and Flatpak refuses an update that is
  # older than what is installed.
  flatpak build-commit-from --no-update-summary \
    --timestamp="$(git log -1 --format=%cI)" \
    --gpg-homedir="$home" --gpg-sign="$key" \
    --src-ref="app/$APP_ID/$ARCH/master" repo "app/$APP_ID/$ARCH/stable"
  gpg --homedir "$home" --batch --export "$key" > "$RUNNER_TEMP/cordial.gpg"
  args=(--repo-url="$PAGES_REPO_URL" --gpg-keys="$RUNNER_TEMP/cordial.gpg")
fi
flatpak build-bundle repo "$out" "$APP_ID" "$branch" \
  --arch="$ARCH" "${args[@]}" \
  --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo
# `merge` decides `stable` itself, from the live site.
if [ "$branch" = stable ]; then
  ostree --repo=repo refs --delete "app/$APP_ID/$ARCH/stable"
fi
ls -lh "$out"
echo "BUNDLE=$out" >> "$GITHUB_ENV"
