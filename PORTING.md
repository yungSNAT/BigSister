# Language choices

BigSister and its offline maintenance command use Rust. Run the pricing comparison from the checkout:

```sh
cargo run --locked --manifest-path tools/check-prices-drift/Cargo.toml -- --bundled src/prices.json --reference reference.json --json
```

The command reads both snapshots under `--root`, which defaults to the current directory. For models with an input rate it compares input and output rates, including prompt-size tiers. It prints the comparison to standard output and exits 0 when the prices agree, 1 when an input cannot be read or parsed and 2 when prices differ.

Add `--genai-prices <FILE>...` to cross-check provider files from `pydantic/genai-prices` (for example `prices/providers/google.yml`), downloaded under `--root` beforehand; the command itself makes no network calls. For each bundled model with dated schedules there, it compares the input and output rates of the latest `constraint.start_date` schedule, whether past or future, and lists each mismatch under `scheduled` with its start date. A scheduled change therefore counts as drift until the bundled rates match it. Bundled `effective_schedules` hold dated input rates only, and a model that has them loses its output price, so keep undated rates until a scheduled change takes effect.

The separate crate keeps this command and its exact float parsing out of the distributed BigSister binary.

## Benchmark kit

`bench/sup.c` is the static supervisor inside the Linux sandbox. Its small compiler and runtime requirements let the fixture monitor run in an isolated root without installing Rust or its dependencies there. The supervisor and its published benchmark receipts remain in their recorded stack to preserve comparable measurements.

`bench/run.sh` uses Bash to configure namespaces, assemble the isolated root and run the benchmark tools. The benchmark instructions and published commands rely on that entry point. The measurement and report logic lives in the Rust crate under `bench/`.
