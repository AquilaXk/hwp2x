## Summary

<!-- Describe what this PR changes and why. -->

Fixes #<!-- issue number if applicable -->

## Regression Test

<!-- Explain the failing test added before the fix (or why a regression test is not applicable). -->

- [ ] Added or updated regression test(s) covering the reported bug or edge case

## Verification Checklist

- [ ] `cargo fmt --all -- --check` passes cleanly
- [ ] `cargo clippy --all-targets --all-features -- -D warnings` passes with 0 warnings
- [ ] `cargo check --no-default-features` and `cargo check --all-features` pass
- [ ] `cargo clippy --lib --target wasm32-unknown-unknown --no-default-features --features wasm -- -D warnings` passes with 0 warnings
- [ ] `cargo test --all-targets` and `cargo test --doc` pass
- [ ] `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps` passes
- [ ] Zero `unsafe` code introduced in core (`src/`)
- [ ] Public specifications only (no copied external source or confidential/copyrighted test documents)
- [ ] Determinism preserved for CFB / ZIP / PDF / SVG outputs (`BTreeMap`, no wall-clock timestamps)
- [ ] `CHANGELOG.md` updated under `[Unreleased]` (for user-visible changes)
