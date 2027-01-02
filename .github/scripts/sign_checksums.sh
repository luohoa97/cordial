#!/bin/bash
# Put the files attach_to_release.sh uploaded into the release's one SHA256SUMS
# and sign it. Needs IDENTITY, the certificate identity of attach-to-release.yml
# at this tag, plus RUNNER_TEMP, GITHUB_REF_NAME, GH_REPO and what else `gh` needs.
set -euo pipefail

mapfile -t files < "$RUNNER_TEMP/attached.txt"
sha256sum "${files[@]}" | sed -E 's|  .*/|  |' > "$RUNNER_TEMP/ours"
cd "$(mktemp -d)"
# release.yml and flatpak.yml both get here for one tag, so the second adds to
# the first one's list. Only a list this workflow signed at this tag is added
# to: signing whatever is on the page would vouch for files nobody here built.
touch theirs
assets=$(gh release view "$GITHUB_REF_NAME" --json assets --jq '.assets[].name')
if grep -qx SHA256SUMS <<< "$assets"; then
    gh release download "$GITHUB_REF_NAME" -p SHA256SUMS -p SHA256SUMS.cosign.bundle
    if ! cosign verify-blob --bundle SHA256SUMS.cosign.bundle \
            --certificate-identity "$IDENTITY" \
            --certificate-oidc-issuer https://token.actions.githubusercontent.com \
            --certificate-github-workflow-repository "$GH_REPO" \
            SHA256SUMS; then
        echo "error: the SHA256SUMS on the release was not signed by this workflow at this tag." >&2
        echo "error: delete it and its bundle, then re-run this job in both workflows." >&2
        exit 1
    fi
    # A re-run replaces its own lines rather than repeating them.
    awk 'NR == FNR { ours[$2]; next } !($2 in ours)' "$RUNNER_TEMP/ours" SHA256SUMS > theirs
fi
sort -k2 "$RUNNER_TEMP/ours" theirs > SHA256SUMS
cat SHA256SUMS
# Keyless: the job's own OIDC token becomes the certificate, so there is no key
# to keep or rotate. --yes accepts the public transparency-log (Rekor) entry.
# AppImages in use read this bundle format to update themselves (ADR-111): under
# another one, cosign 3's default, they refuse and send people to the page.
cosign sign-blob --yes --bundle SHA256SUMS.cosign.bundle SHA256SUMS
gh release upload "$GITHUB_REF_NAME" SHA256SUMS SHA256SUMS.cosign.bundle --clobber
