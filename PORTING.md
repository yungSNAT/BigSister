# Language choices

BigSister and its offline maintenance command use Rust. Run the pricing comparison from the checkout:

```sh
cargo run --locked --manifest-path tools/check-prices-drift/Cargo.toml -- --bundled src/prices.json --reference reference.json --json
```

The command reads both snapshots under `--root`, which defaults to the current directory. For models with an input rate it compares input and output rates, including prompt-size tiers. It prints the comparison to standard output and exits 0 when the prices agree, 1 when an input cannot be read or parsed and 2 when prices differ.

Add `--genai-prices <FILE>... --as-of <YYYY-MM-DD>` to cross-check provider files from `pydantic/genai-prices` (for example `prices/providers/google.yml`), downloaded under `--root` beforehand; the command itself makes no network calls, and `--reference` becomes optional. For each bundled model with `constraint.start_date` schedules there, the schedule in effect on the `--as-of` date is compared with the bundled input and output rates, including prompt-size tiers, and a mismatch is listed under `dated` and counts as drift. The next later schedule that differs is listed under `upcoming` without failing the check. The weekly `Price schedules` workflow downloads the Anthropic, Google, OpenAI and xAI files and runs this check for the current UTC date.

When a bundled model defines `effective_schedules`, the command evaluates those RFC 3339 schedules for each checked date using input rates only, matching BigSister's runtime (`src/prices/effective.rs`, where a model with `effective_schedules` has no dated output price). Any dated `output_mtok` rate in `genai-prices` therefore still reports drift until the runtime price model supports dated output rates; updating flat undated rates when a scheduled change takes effect reprices earlier calls too.

The separate crate keeps this command and its exact float parsing out of the distributed BigSister binary.

## Benchmark kit

`bench/sup.c` is the static supervisor inside the Linux sandbox. Its small compiler and runtime requirements let the fixture monitor run in an isolated root without installing Rust or its dependencies there. The supervisor and its published benchmark receipts remain in their recorded stack to preserve comparable measurements.

`bench/run.sh` uses Bash to configure namespaces, assemble the isolated root and run the benchmark tools. The benchmark instructions and published commands rely on that entry point. The measurement and report logic lives in the Rust crate under `bench/`.
