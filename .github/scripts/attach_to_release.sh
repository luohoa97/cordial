#!/bin/bash
set -euo pipefail
read -r -a globs <<< "$FILE_GLOBS"
find_expr=()
for g in "${globs[@]}"; do
  [ "${#find_expr[@]}" -eq 0 ] || find_expr+=(-o)
  find_expr+=(-name "$g")
done
mapfile -t files < <(find dist -type f \( "${find_expr[@]}" \) \
    -not -name '*debuginfo*' -not -name '*debugsource*' \
    -not -name '*-debug-*' | sort)
# Named before uploading, because a release carrying only some of
# what was expected is worse than one that fails: nobody notices
# the gap.
printf 'attaching:\n'
printf '  %s\n' "${files[@]}"
if [ "${#files[@]}" -ne "$EXPECTED_COUNT" ]; then
    echo "error: expected exactly $EXPECTED_COUNT file(s), found ${#files[@]}" >&2
    exit 1
fi
# Every workflow that ends up here calls `gh release upload`, which
# fails outright when the release does not exist -- so, absent this,
# every release depends on somebody making it by hand first, and the
# one time nobody did, a run this had been split into attached its
# output to nothing. `--verify-tag` refuses to invent a release for a
# tag that has not actually been pushed.
notes="docs/releases/${GITHUB_REF_NAME}.md"
if ! gh release view "$GITHUB_REF_NAME" >/dev/null 2>&1; then
    if [ -f "$notes" ]; then
        # GitHub shows each newline in a release body as a line
        # break, and the notes are wrapped.
        python3 .github/scripts/unwrap_notes.py "$notes" > "$RUNNER_TEMP/notes.md"
        gh release create "$GITHUB_REF_NAME" --verify-tag \
            --title "Cordial ${GITHUB_REF_NAME#v}" --notes-file "$RUNNER_TEMP/notes.md"
        # **Announcing has to be asked for here, because publishing
        # the release does not ask for it.** discord-release.yml
        # listens for `release: published`, and GitHub does not
        # start a workflow from an event its own `GITHUB_TOKEN`
        # created -- which is the token the line above uses. So the
        # announcement never fired for v0.13.0 and had to be sent by
        # hand, which is the exact failure discord-release.yml's own
        # header describes happening to v0.11.0.
        #
        # `workflow_dispatch` is the documented exception to that
        # rule: events from it do start a run even under
        # `GITHUB_TOKEN`. It goes inside this branch rather than
        # after it because only the first workflow to arrive creates
        # the release, so this fires exactly once however many
        # package builds call this file.
        #
        # Failure to dispatch does not fail the release. The
        # packages are attached by then and an unannounced release
        # is worth strictly more than no release; the missing
        # announcement is visible in this log and re-sendable from
        # the Actions tab.
        gh workflow run discord-release.yml \
            --ref "$GITHUB_REF_NAME" -f tag="$GITHUB_REF_NAME" \
            || echo "warning: could not dispatch the Discord announcement; send it by hand" >&2
    else
        # No notes written is worth failing over rather than
        # publishing a release with a generated changelog: this
        # project's notes say what is still broken, and an
        # auto-generated list of commit subjects does not.
        echo "error: no release notes at $notes" >&2
        exit 1
    fi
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
