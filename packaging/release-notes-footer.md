
---

### Install or update

- **Existing install:** `sudo gammity update` downloads this release, verifies it (minisign signature of
  `SHA256SUMS`, then the tarball checksum) and replaces the binary; `sudo gammity update --rollback` restores the
  previous one. `gammity update --check` only reports.
- **Manual download:** take `gammity-{{VERSION}}-<arch>-linux-musl.tar.gz`, `SHA256SUMS` and `SHA256SUMS.minisig`
  from the assets below and verify them with the release public key
  ([`packaging/minisign.pub`](https://github.com/{{REPOSITORY}}/blob/{{TAG}}/packaging/minisign.pub), key id
  `1E578F6EED39E21A`):

  ```sh
  minisign -Vm SHA256SUMS -P RWQa4jntbo9XHh4Q5HpBBLIaB3T06TXwkgE7TTxAstR0p7GMjqSIZy4U
  sha256sum -c --ignore-missing SHA256SUMS
  ```

  Installation as a systemd service is described in
  [docs/operations.md](https://github.com/{{REPOSITORY}}/blob/{{TAG}}/docs/operations.md).
