# Contributing

Thank you for looking. commerce-db is early: the design is in
[`docs/design.md`](docs/design.md), the plan in
[`docs/roadmap.md`](docs/roadmap.md), and the work in
[issues](https://github.com/andrevnobre/commerce-db/issues) grouped by
milestone.

## Before you write code

- **Small fixes** — a typo, a failing edge case, a clearer error — are
  welcome as pull requests directly.
- **Anything larger** — a new feature, a change to the protocol or the
  storage format, a new dependency — starts as an issue. Most of the
  project is design decisions recorded with their trade-offs; a change
  that reopens one should argue it there first.
- **Questions about the design** are issues too. "Why not X?" is a fine
  title.

## Building and testing

The repository holds a Rust workspace, two SDKs and an example app. CI
runs everything below on every pull request.

```sh
# Rust: storage, keys, catalog, shapes, probe, bench, server
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked

# Go SDK (sdk/go) — against a running server for the end-to-end test
cargo run --release -p server &
cd sdk/go && COMMERCEDB_ADDR=127.0.0.1:50051 go test ./...

# TypeScript SDK (sdk/ts)
cd sdk/ts && npm ci && npm run typecheck && COMMERCEDB_ADDR=127.0.0.1:50051 npm test

# Demo store (apps/demo-store)
cd apps/demo-store && npm ci && npm run sdk && npm run typecheck && npx next build
```

The Rust toolchain is pinned in `rust-toolchain.toml` and installed by
rustup. After changing `crates/server/proto`, regenerate the SDKs' code
(`buf generate` in `sdk/go`, `npm run generate` in `sdk/ts`); CI fails if
the committed code does not match the contract.

## Conventions

- Code, comments, commit messages and documentation are in English.
- A commit message says what changed and why, in full sentences.
- A decision with alternatives goes in `docs/design.md`, next to the
  others, with what was rejected and why.
- Tests come with the change. The storage layer is tested against crashes
  and against reference models; the materialized answers against an oracle;
  keep to that standard where it applies.

## Sign your work (DCO)

Contributions are accepted under the project's licence, the
[GNU AGPL v3](LICENSE), with the
[Developer Certificate of Origin](https://developercertificate.org/): by
signing off a commit you certify that you wrote it, or otherwise have the
right to submit it under that licence.

Sign off by adding a line to each commit message, which `git commit -s`
does for you:

```
Signed-off-by: Your Name <you@example.com>
```

The name and email must match the commit's author. A CI check verifies
every commit of a pull request; to fix one that is missing it,
`git commit --amend -s` or `git rebase --signoff main`, then force-push.

## Conduct

Be kind and assume good faith; see the [code of conduct](CODE_OF_CONDUCT.md).
Security issues are reported privately; see [SECURITY.md](SECURITY.md).
