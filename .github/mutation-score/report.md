# Mutation score (CLI options)

Measured locally on 2026-12-13 UTC at [b716cb0424dcced9416e22367d72ab9daf1ef4ae](https://github.com/yungSNAT/BigSister/commit/b716cb0424dcced9416e22367d72ab9daf1ef4ae) · [src/cli.rs](https://github.com/yungSNAT/BigSister/blob/b716cb0424dcced9416e22367d72ab9daf1ef4ae/src/cli.rs).

**33.3%** from 7 caught, 14 missed and 0 timed out. Excluded for compilation errors in the mutated source · 0.

Selected tests passed in both the clean run and the baseline · 4.

| Mutation | Outcome |
| --- | --- |
| `src/cli.rs:164:5: replace parse_usd_per_mtok -> Result<f64, String> with Ok(0.0)` | MissedMutant |
| `src/cli.rs:164:5: replace parse_usd_per_mtok -> Result<f64, String> with Ok(1.0)` | MissedMutant |
| `src/cli.rs:164:5: replace parse_usd_per_mtok -> Result<f64, String> with Ok(-1.0)` | MissedMutant |
| `src/cli.rs:165:20: replace match guard usd > 0.0 && usd <= 1000.0 with true in parse_usd_per_mtok` | MissedMutant |
| `src/cli.rs:165:20: replace match guard usd > 0.0 && usd <= 1000.0 with false in parse_usd_per_mtok` | MissedMutant |
| `src/cli.rs:165:30: replace && with \|\| in parse_usd_per_mtok` | MissedMutant |
| `src/cli.rs:165:24: replace > with == in parse_usd_per_mtok` | MissedMutant |
| `src/cli.rs:165:24: replace > with < in parse_usd_per_mtok` | MissedMutant |
| `src/cli.rs:165:24: replace > with >= in parse_usd_per_mtok` | MissedMutant |
| `src/cli.rs:165:37: replace <= with > in parse_usd_per_mtok` | MissedMutant |
| `src/cli.rs:172:5: replace parse_fail_on -> Result<(String, usize), String> with Ok((String::new(), 0))` | MissedMutant |
| `src/cli.rs:172:5: replace parse_fail_on -> Result<(String, usize), String> with Ok((String::new(), 1))` | MissedMutant |
| `src/cli.rs:172:5: replace parse_fail_on -> Result<(String, usize), String> with Ok(("xyzzy".into(), 0))` | MissedMutant |
| `src/cli.rs:172:5: replace parse_fail_on -> Result<(String, usize), String> with Ok(("xyzzy".into(), 1))` | MissedMutant |
| `src/cli.rs:179:5: replace parse_fail_on_delta -> Result<(String, f64), String> with Ok((String::new(), 0.0))` | CaughtMutant |
| `src/cli.rs:179:5: replace parse_fail_on_delta -> Result<(String, f64), String> with Ok((String::new(), 1.0))` | CaughtMutant |
| `src/cli.rs:179:5: replace parse_fail_on_delta -> Result<(String, f64), String> with Ok((String::new(), -1.0))` | CaughtMutant |
| `src/cli.rs:179:5: replace parse_fail_on_delta -> Result<(String, f64), String> with Ok(("xyzzy".into(), 0.0))` | CaughtMutant |
| `src/cli.rs:179:5: replace parse_fail_on_delta -> Result<(String, f64), String> with Ok(("xyzzy".into(), 1.0))` | CaughtMutant |
| `src/cli.rs:179:5: replace parse_fail_on_delta -> Result<(String, f64), String> with Ok(("xyzzy".into(), -1.0))` | CaughtMutant |
| `src/cli.rs:181:8: delete ! in parse_fail_on_delta` | CaughtMutant |

Rust mutation score v1 uses 100 × caught / (caught + missed + timed out), rounded down to one decimal place. No viable mutants gives N/A. Only the named production file is in scope. No extra exclusions.

## Reproduce the measurement

Use a disposable checkout of the measured commit on Linux x86-64 with Rust 1.99.1 and cargo-mutants 27.1.0. The run used default features and offline dependencies.

~~~sh
export CARGO_PROFILE_TEST_DEBUG=0 CARGO_TERM_COLOR=never RUST_TEST_THREADS=1
cargo test --locked -p bigsister --lib cli::tests::
cargo mutants --no-config --no-shuffle --package bigsister --file src/cli.rs --cargo-arg=--locked --cargo-arg=--lib --cargo-test-arg=cli::tests:: --jobs 1 --timeout 90
~~~

## Updates

This is the last verified result for the scope above. To refresh it, run the manual mutation workflow on the default branch, check the evidence and submit the report and badge together for review. A failed run leaves the last verified result in place.
