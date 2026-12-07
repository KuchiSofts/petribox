## What and why

<!-- What does this change, and what problem does it solve? Link the issue: "Fixes #123". -->

## How it was tested

<!-- Commands you ran, and for engine or image changes, whether the real-VM tests passed. -->

## Checklist

- [ ] `cargo fmt --all`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] `cargo xtask privacy-check`
- [ ] Bug fixes come with a test that failed before the fix
- [ ] No OS images, ISOs, disk files, vendor logos or vendor artwork added
- [ ] Docs and CHANGELOG.md updated if behavior changed
