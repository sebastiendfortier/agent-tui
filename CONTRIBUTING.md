# Contributing to `agent-tui`

## Local development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Building a static Linux `musl` binary

```bash
./build.sh
```

## Release process

1. Bump `version` in `Cargo.toml` and update `CHANGELOG.md`.
2. Commit and push to `main`.
3. Tag `vX.Y.Z` and push the tag — GitHub Actions automatically builds and publishes cross-platform static releases with `SHA256SUMS.txt`.
