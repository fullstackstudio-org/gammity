# Test-only minisign material

TEST ONLY. `test-only-minisign.pub` is a throwaway key pair generated with `minisign -G -W` for the
tests; its secret key was never committed and is not used anywhere. `SHA256SUMS.minisig` is a real
`minisign 0.12` signature of `SHA256SUMS` (trusted comment `gammity v9.9.9 SHA256SUMS`), so the
tests prove that what the release workflow produces verifies with `minisign-verify`.

The release signing public key is `packaging/minisign.pub`.
