# Contributing

## Process

Open an issue to report a bug or discuss a substantial change, and submit code or documentation changes as pull requests against `main`. Keep each pull request focused on one purpose.

Do not report security vulnerabilities in public issues or pull requests. Follow [SECURITY.md](SECURITY.md) to report them privately.

## Privacy contract

BigSister is offline by default and never prints message text, tool inputs or tool outputs. Keep `--prices-update` restricted to the documented HTTPS pricing endpoint, never add background network calls and use only synthetic fixtures in tests, never real transcripts.

## Checks

`rust-toolchain.toml` pins the toolchain. Run these checks locally before opening a pull request:

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --doc --locked
```

If you change `tools/check-prices-drift`, run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked` with `--manifest-path tools/check-prices-drift/Cargo.toml`.

Changes to transcript readers, detectors, `diff` or report renderers should also survive the fuzz target in `fuzz/`, which CI runs for 5 minutes every Monday (`cargo +nightly fuzz run transcript`).

## Test policy

New features and bug fixes must include automated tests in `tests/` or a `#[cfg(test)]` module. For a bug fix, include a regression test that fails without the fix and passes with it. Changes that touch output formatting or transcript readers must keep the privacy sentinel tests passing, and any crash artefact from `fuzz/artifacts/` must be turned into a regression test before fixing it.

CI enforces line coverage and Codecov patch coverage gates across Linux, macOS and Windows, together with SonarCloud, Codacy and CodeQL checks.

## Licence

Contributions are licensed under Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
