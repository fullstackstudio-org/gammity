# Contributing to gammity

Thank you for helping. A few rules keep the project healthy:

- Code, comments, UI text, docs and commit messages are in English.
- Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`
  before you open a pull request; for the dashboard also `npm run check` and `npm run build` in `ui/`.
- Never put real stream addresses, provider URLs, passwords or tokens in code, examples or tests. Local configs
  with real addresses are named `*.local.json` and stay out of the repository.
- **Conditional access:** issues and pull requests that contain keys, control words, card data, CAID lists of
  operators or server addresses are not accepted and will be closed. gammity ships no keys, card data or server
  addresses; see the legal note in [docs/cas.md](docs/cas.md).

Contributions are licensed under the project's licenses (Apache-2.0 OR MIT).
