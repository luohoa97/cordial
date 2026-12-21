# Rosemary downloads: what Sigstore would add, for review

Written for the maintainer. Nothing here has been implemented, and the code
that downloads Rosemary does not verify a Sigstore signature today
([ADR-068](../adr/ADR-068-cordial-downloads-rosemary.md)).

## What Cordial checks now

`cordial_update::rosemary` fetches the newest stable release of the fork and
checks, before it makes the AppImage executable:

1. The file's SHA-256 matches the release's `SHA256SUMS`.
2. The release's provenance bundle has an in-toto subject naming this file with
   this digest.
3. The file is an ELF for the CPU asked for.

All three come from the same GitHub release. Anyone who can edit the release
edits all three together, so this catches a damaged download and nothing more.
The user is trusting TLS to GitHub and the account that owns the repository.

## What is missing

The bundle `actions/attest-build-provenance` writes also holds the signing
certificate (Fulcio), its chain, and a transparency-log entry (Rekor). Checking
those would show the file was built by a named workflow in the named repository,
which an edited release cannot fake. That is the check Cordial does not do.

## Options

- **The `sigstore` crate.** Verifies a bundle against a trusted root and a
  certificate identity. Pulls a large dependency tree into `cordial-update`, and
  the trusted root needs refreshing (TUF) or vendoring with a release cadence.
- **Shell out to `gh attestation verify` or `cosign`.** Small code, but neither
  is installed on most machines and Flatpak cannot see the host's.
- **Verify by hand** (certificate chain to a vendored Fulcio root, ECDSA over the
  DSSE payload, SET over the Rekor entry). Smallest dependency set and the
  riskiest to get subtly wrong.

Whichever is chosen, pin the identity, not just "some GitHub workflow": the
certificate's subject must be this repository's `cordial-release.yml` at the
ref the releases are built from, and the OIDC issuer
`https://token.actions.githubusercontent.com`. Verify against the real
workflow's identity before pinning; it has not been looked up here.

## Decision for the maintainer

Whether the extra dependency and the trusted-root upkeep are worth it for an
experimental runtime. If they are not, the honest alternative is to keep the
current three checks and say so, as the docs do now. Either way, the maintainer
should hold admin on the `luohoa97/rosemary` repository, because the whole chain
rests on who can publish its releases.
