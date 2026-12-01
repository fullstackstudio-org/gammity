# Releasing

A release is a pushed tag `vX.Y.Z` (semantic versioning; `vX.Y.Z-rc.N` and other suffixes become GitHub
pre-releases). `.github/workflows/release.yml` builds the static musl binaries, signs the checksums and publishes
the GitHub release. Nothing else needs to be done by hand.

## Procedure

1. Make sure `main` is green in CI.
2. Set the version in the workspace `Cargo.toml` (`[workspace.package] version = "X.Y.Z"`) and in the
   `version` of every internal `gammity-*` entry under `[workspace.dependencies]`, then run `cargo build` so
   `Cargo.lock` follows. Do not tag before that build succeeds.
3. In `CHANGELOG.md`, move the entries under `## [Unreleased]` into a new section directly below it:

   ```markdown
   ## [Unreleased]

   ## [X.Y.Z] - YYYY-MM-DD

   ### Added
   - ...
   ```

   The format is [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Leave `## [Unreleased]` in place (CI
   checks that it exists). Check the section with `scripts/changelog-section.sh X.Y.Z`: it prints the release
   notes and fails when the section is missing or empty.
4. Commit (`Release vX.Y.Z`), merge to `main`, then tag that commit and push the tag:

   ```sh
   git tag -a vX.Y.Z -m "gammity vX.Y.Z"
   git push origin vX.Y.Z
   ```

## What the workflow does

- **Release notes** (first job): `scripts/changelog-section.sh` takes the `## [X.Y.Z] - YYYY-MM-DD` section of
  `CHANGELOG.md` and appends `packaging/release-notes-footer.md` (install, update and verification instructions).
  Without that section the release fails before anything is built; fix the changelog, move the tag
  (`git tag -f`, `git push -f origin vX.Y.Z`) and push again.
- **Build**: static musl binaries for x86_64 and aarch64 with the dashboard embedded, checked with `ldd` and
  `gammity version`.
- **Publish**: `SHA256SUMS` over the tarballs, bare binaries and `tune.sh` (the host tuning script, also in the tarballs), signed with minisign as `SHA256SUMS.minisig`
  with the trusted comment `gammity vX.Y.Z SHA256SUMS`. The secret key is the repository secret
  `MINISIGN_SECRET_KEY` (an unencrypted minisign secret key); it is written to a private temporary file for the
  signing step only. The signature is then verified against `packaging/minisign.pub` (the key embedded in the
  binaries), and the release is created with the notes file.

`gammity update` refuses a release whose `SHA256SUMS.minisig` is missing, does not verify with the embedded key or
whose trusted comment does not name the tag (docs/operations.md, "Updating").

## Rotating the signing key

Generate a new key pair with `minisign -G -W`, store the secret key as `MINISIGN_SECRET_KEY`, commit the public
key as `packaging/minisign.pub` and release. Binaries built before the rotation only accept releases signed with
the old key, so sign one transition release with the old key that contains the new public key, or tell users to
update manually once.
