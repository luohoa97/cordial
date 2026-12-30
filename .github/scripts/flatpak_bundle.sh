#!/bin/bash
# flatpak.yml's "Build a single-file bundle": cuts it from this leg's `repo`.
#
# Environment: APP_ID, ARCH, PAGES_REPO_URL, SIGNING ("true" or not), GPG_HOME,
# GPG_KEY_ID, and the runner's GITHUB_REF_NAME, GITHUB_REF_TYPE, RUNNER_TEMP and
# GITHUB_ENV, which gets BUNDLE=<file>.
set -euo pipefail
ref="${GITHUB_REF_NAME:-main}"
# Pull-request refs such as 49/merge must not become directories.
ref="${ref//\//-}"
# The architecture keeps the two legs' files from colliding.
out="Cordial-${ref}-${ARCH}.flatpak"
# A release's bundle follows the remote's `stable`. A `master` bundle must not
# name the remote, or `flatpak update` would move its user onto every commit to
# main, so a bundle built off a tag, or unsigned, names none and stays as it is.
branch=master
args=()
if [ "$GITHUB_REF_TYPE" = tag ] && [ "$SIGNING" = true ]; then
  branch=stable
  # Dated by the tagged commit. The remote's `stable` is a separate
  # commit made in another run, and Flatpak refuses an update that is
  # older than what is installed.
  flatpak build-commit-from --no-update-summary \
    --timestamp="$(git log -1 --format=%cI)" \
    --gpg-homedir="$GPG_HOME" --gpg-sign="$GPG_KEY_ID" \
    --src-ref="app/$APP_ID/$ARCH/master" repo "app/$APP_ID/$ARCH/stable"
  gpg --homedir "$GPG_HOME" --batch --export "$GPG_KEY_ID" > "$RUNNER_TEMP/cordial.gpg"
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
