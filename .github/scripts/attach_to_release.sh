#!/bin/bash
# Upload the downloaded files under dist/ to the release for this tag, creating
# the release first if nothing has yet. Run by attach-to-release.yml from the
# repository root, with FILE_GLOBS, EXPECTED_COUNT, RUNNER_TEMP, GITHUB_REF_NAME
# and what `gh` needs. Leaves the list of uploaded files for sign_checksums.sh.
set -euo pipefail

# Debug packages are never offered as downloads.
read -r -a globs <<< "$FILE_GLOBS"
find_expr=()
for g in "${globs[@]}"; do
  [ "${#find_expr[@]}" -eq 0 ] || find_expr+=(-o)
  find_expr+=(-name "$g")
done
mapfile -t files < <(find dist -type f \( "${find_expr[@]}" \) \
    -not -name '*debuginfo*' -not -name '*debugsource*' \
    -not -name '*-debug-*' | sort)
# Named and counted before anything is uploaded: a release carrying only some
# packages is worse than a failed job, because nobody notices the gap.
printf 'attaching:\n'
printf '  %s\n' "${files[@]}"
if [ "${#files[@]}" -ne "$EXPECTED_COUNT" ]; then
    echo "error: expected exactly $EXPECTED_COUNT file(s), found ${#files[@]}" >&2
    exit 1
fi
# Whichever caller arrives first creates the release. It needs written notes: a
# generated list of commit subjects would not say what is still broken.
# `--verify-tag` refuses to invent a release for a tag nobody pushed.
notes="docs/releases/${GITHUB_REF_NAME}.md"
if ! gh release view "$GITHUB_REF_NAME" >/dev/null 2>&1; then
    if [ ! -f "$notes" ]; then
        echo "error: no release notes at $notes" >&2
        exit 1
    fi
    # GitHub shows each newline in a release body as a line break, and the
    # notes are wrapped.
    python3 .github/scripts/unwrap_notes.py "$notes" > "$RUNNER_TEMP/notes.md"
    # Under the notes, so it sits just above the list of files.
    cat >> "$RUNNER_TEMP/notes.md" <<EOF

## Which file do I want?

**Flatpak is recommended.** \`x86_64\` and \`amd64\` are ordinary PCs, \`aarch64\` and \`arm64\` are ARM.

| Your system | File |
|---|---|
| Any distribution (recommended) | \`.flatpak\` |
| Debian, Ubuntu | \`.deb\` |
| Fedora 44 or 45 | \`.rpm\` with your release in the name (\`fc44\`, \`fc45\`) |
| Arch (x86-64) | \`.pkg.tar.zst\` |
| Any distribution, without installing | \`.AppImage\` |

You do not need the \`.zsync\`, \`.symbols.txt.gz\` or \`SHA256SUMS\` files to install.

The \`.AppImage\`, \`.deb\`, \`.rpm\` and \`.pkg.tar.zst\` downloads do not update themselves. The \`.flatpak\` updates with \`flatpak update\`. For updates through your package manager, see the [install guide](https://github.com/luohoa97/cordial/blob/${GITHUB_REF_NAME}/docs/install.md).
EOF
    gh release create "$GITHUB_REF_NAME" --verify-tag \
        --title "Cordial ${GITHUB_REF_NAME#v}" --notes-file "$RUNNER_TEMP/notes.md"
    # The announcement has to be dispatched: GitHub starts no workflow from a
    # `release: published` made with its own GITHUB_TOKEN, but does from a
    # `workflow_dispatch`. Only here, so it goes out once however many callers
    # there are. A failure is a warning: it can be re-sent from the Actions tab.
    gh workflow run discord-release.yml \
        --ref "$GITHUB_REF_NAME" -f tag="$GITHUB_REF_NAME" \
        || echo "warning: could not dispatch the Discord announcement; send it by hand" >&2
fi

# **A published file is never replaced by a different one.** The AUR's
# cordial-bin pins the Arch package's sha256, so new bytes under an
# old name fail every install of it. Builds are not reproducible, so
# repeating a whole run, or moving a tag, would do exactly that.
# Re-running only this job uploads the same bytes and still works.
published=$(gh release view "$GITHUB_REF_NAME" --json assets \
    --jq '.assets[] | "\(.name) \(.digest)"')
for f in "${files[@]}"; do
    old=$(awk -v n="${f##*/}" '$1 == n { print $2 }' <<< "$published")
    if [ -n "$old" ] && [ "$old" != "sha256:$(sha256sum "$f" | cut -d' ' -f1)" ]; then
        echo "error: ${f##*/} is already published with other contents." >&2
        echo "error: release a new version, or delete that asset first if nothing pins it yet." >&2
        exit 1
    fi
done
gh release upload "$GITHUB_REF_NAME" "${files[@]}" --clobber
# Kept for the signing step below, which must sign exactly the
# files that were attached and not whatever a second `find` turns up.
printf '%s\n' "${files[@]}" > "$RUNNER_TEMP/attached.txt"
