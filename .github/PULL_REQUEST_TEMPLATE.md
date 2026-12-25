## Summary

<!-- Describe what this PR changes and why. -->

Fixes #<!-- issue number if applicable -->

## Verification Checklist

- [ ] `cargo fmt --all -- --check` passes cleanly
- [ ] `cargo clippy --all-targets -- -D warnings` passes with 0 warnings
- [ ] `cargo clippy --lib --target wasm32-unknown-unknown --features wasm -- -D warnings` passes with 0 warnings
- [ ] `cargo test --all-targets` and `cargo test --doc` pass
- [ ] Zero `unsafe` code introduced in core (`src/`)
- [ ] Clean-room policy respected (public specifications only; no copied external source or confidential/copyrighted test documents)
- [ ] Determinism preserved for CFB / ZIP / PDF / SVG outputs (`BTreeMap`, no wall-clock timestamps)
- [ ] `CHANGELOG.md` updated under `[Unreleased]` (for user-visible changes)
