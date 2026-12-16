# Offline transcript scan benchmark

On 12 December 2026, `bigsister` (`main` commit `93779de1`, static `x86_64-unknown-linux-musl` binary) was benchmarked head to head offline on Linux x86-64 against [agenttrace](https://github.com/luoyuctl/agenttrace) v0.10.1 and [CodeBurn](https://github.com/getagentseal/codeburn) v0.9.28 over a deterministic synthetic 100-session Claude Code JSONL corpus (6,000 replies, 20,399,000 tokens, 22,576,200 bytes). BigSister won every pre-registered scored row against both tools.

## Results: BigSister vs agenttrace v0.10.1

| Metric | BigSister (`93779de1`, static musl) | agenttrace v0.10.1 | Ratio (agenttrace / BigSister) |
| --- | ---: | ---: | ---: |
| Installed payload (bytes) | 7,795,120 | 11,721,312 | 1.50x |
| Cold `--version`, median (range), ms | 26.126 (25.020 to 28.663) | 34.495 (33.367 to 35.707) | 1.32x |
| Cold `--version`, peak RSS median, KiB | 1,672 | 5,668 | 3.39x |
| Warm `--version`, median (range), ms | 1.003 (0.585 to 1.343) | 2.420 (1.959 to 3.565) | 2.41x |
| Warm `--version`, peak RSS median, KiB | 1,672 | 5,808 | 3.47x |
| 100-session JSONL scan, warm median (range), ms | 28.873 (26.144 to 39.883) | 42.556 (42.046 to 44.325) | 1.47x |
| 100-session JSONL scan, peak RSS median, KiB | 10,824 | 27,460 | 2.54x |

## Results: BigSister vs CodeBurn v0.9.28

| Metric | BigSister (`93779de1`, static musl) | CodeBurn v0.9.28 (Node.js v22.23.5) | Ratio (CodeBurn / BigSister) |
| --- | ---: | ---: | ---: |
| Installed payload (bytes) | 7,795,120 | 46,544,948 (`node_modules`, excl. Node.js) | 5.97x |
| Cold `--version`, median (range), ms | 26.126 (25.020 to 28.663) | 1,357.272 (1,317.036 to 1,395.478) | 51.95x |
| Cold `--version`, peak RSS median, KiB | 1,672 | 148,120 | 88.59x |
| Warm `--version`, median (range), ms | 1.003 (0.585 to 1.343) | 779.264 (730.096 to 902.524) | 776.93x |
| Warm `--version`, peak RSS median, KiB | 1,672 | 148,770 | 88.98x |
| 100-session JSONL scan, warm median (range), ms | 28.873 (26.144 to 39.883) | 1,439.107 (1,417.240 to 1,469.744) | 49.84x |
| 100-session JSONL scan, peak RSS median, KiB | 10,824 | 252,132 | 23.29x |

## Re-check on the v0.6.1 release

On 14 December 2026 the released `bigsister` v0.6.1 was run on the same machine against the same agenttrace v0.10.1 binary and CodeBurn v0.9.28, over a corpus regenerated in the shape of the first run: 100 sessions of 60 user and assistant turn pairs, 6,000 replies, 4,770,000 input, 777,000 output, 14,850,000 cache-read and 20,000 cache-creation tokens (20,417,000 in total), 25,742,000 bytes. All 3 tools reported 100 sessions, none skipped, and these token totals; BigSister and CodeBurn also reported 6,000 replies (agenttrace's overview has no reply count). BigSister won all 7 rows against both tools.

| Metric | BigSister v0.6.1 (static musl) | agenttrace v0.10.1 | CodeBurn v0.9.28 (Node.js v22.23.5) | agenttrace / BigSister | CodeBurn / BigSister |
| --- | ---: | ---: | ---: | ---: | ---: |
| Installed payload (bytes) | 7,644,584 | 11,721,312 | 46,545,788 (`node_modules`, excl. Node.js) | 1.53x | 6.09x |
| Cold `--version`, median (range), ms | 23.259 (21.542 to 24.157) | 37.660 (34.772 to 42.340) | 1,488.332 (1,440.690 to 1,514.625) | 1.62x | 63.99x |
| Cold `--version`, peak RSS median, KiB | 1,024 | 5,548 | 152,496 | 5.42x | 148.92x |
| Warm `--version`, median (range), ms | 1.051 (0.563 to 1.100) | 3.515 (1.970 to 3.895) | 846.865 (828.335 to 858.104) | 3.34x | 805.77x |
| Warm `--version`, peak RSS median, KiB | 960 | 5,700 | 153,564 | 5.94x | 159.96x |
| 100-session JSONL scan, warm median (range), ms | 33.596 (29.111 to 45.249) | 49.535 (45.191 to 50.222) | 1,931.606 (1,916.807 to 1,986.099) | 1.47x | 57.50x |
| 100-session JSONL scan, peak RSS median, KiB | 10,800 | 29,504 | 216,332 | 2.73x | 20.03x |

- **Artifacts:** `bigsister-0.6.1-x86_64-unknown-linux-musl.tar.gz` from the v0.6.1 release, checked against its `SHA256SUMS` (binary SHA-256 `9778d7d9406f2ee9a8bdf7223b7d4e9342a34bd1939a470356500e70ec3ac613`); agenttrace checked against the SHA-256 above; CodeBurn installed with `npm install --no-save --ignore-scripts codeburn@0.9.28`, whose `node_modules` came to 46,545,788 bytes.
- **Method changes:** commands, offline namespace, supervisor, cache wiping and trial counts are as below, except that the page cache was dropped before each tool's cold trial and the tools ran in a rotating order each round.
- **Load:** `0.92 2.77 3.52` before timing and `1.33 2.67 3.46` afterwards. An earlier pass the same day, with load rising from `1.38` to `3.22`, also gave BigSister the better median on all 7 rows against both tools.

## Re-check against agenttrace v0.11.0

On 15 December 2026 the same `bigsister` v0.6.1 binary was re-checked with `bench/run.sh` against agenttrace v0.11.0 (`agenttrace-linux-amd64`, `12,872,280` bytes, SHA-256 `be0d47bccc3dc1509697703c33c5d6df1732c00f16b6bd9ae874360e9e4c587a`) and CodeBurn v0.9.28 (`node_modules` `46,547,943` bytes, Node.js v22.23.5) over the same 100-session corpus (6,000 replies, 20,417,000 tokens, 25,742,000 bytes). Parity passed across all 3 tools, and BigSister again won all 7 pre-registered rows against both tools.

| Metric | BigSister v0.6.1 (static musl) | agenttrace v0.11.0 | CodeBurn v0.9.28 (Node.js v22.23.5) | agenttrace / BigSister | CodeBurn / BigSister |
| --- | ---: | ---: | ---: | ---: | ---: |
| Installed payload (bytes) | 7,644,584 | 12,872,280 | 46,547,943 (`node_modules`, excl. Node.js) | 1.68x | 6.09x |
| Cold `--version`, median (range), ms | 214.602 (86.008 to 332.947) | 255.468 (70.228 to 1,348.728) | 7,434.810 (6,053.013 to 15,699.402) | 1.19x | 34.64x |
| Cold `--version`, peak RSS median, KiB | 1,024 | 5,740 | 155,212 | 5.61x | 151.57x |
| Warm `--version`, median (range), ms | 1.008 (0.599 to 1.195) | 2.127 (2.002 to 3.763) | 880.560 (846.606 to 919.328) | 2.11x | 873.57x |
| Warm `--version`, peak RSS median, KiB | 960 | 5,984 | 154,308 | 6.23x | 160.74x |
| 100-session JSONL scan, warm median (range), ms | 32.637 (32.304 to 41.071) | 116.404 (106.337 to 132.731) | 4,236.246 (2,545.683 to 5,194.762) | 3.57x | 129.80x |
| 100-session JSONL scan, peak RSS median, KiB | 9,360 | 16,328 | 217,668 | 1.74x | 23.26x |

- **Load:** `7.11 6.43 7.43` before timing and `6.91 6.87 7.49` afterwards (same Linux x86-64 machine under `agent-heavy`).

## Method

- **Machine:** Linux x86-64 (AMD Ryzen 7 4800H, 16 threads, 30.75 GiB RAM, CachyOS Linux 7.3.8, Node.js v22.23.5). Load average was `1.28 0.95 1.03` before timing and `1.62 1.07 1.06` afterwards. All binaries and corpus files were placed on disk-backed storage (rather than tmpfs) before running `sync; echo 3 > /proc/sys/vm/drop_caches` prior to each cold trial.
- **Versions and artifacts:**
  - BigSister `main` commit `93779de1a6feea812f85353ad74fe237bbb45bfb` built with `cargo build --locked --release --target x86_64-unknown-linux-musl` (standalone static binary `7,795,120` bytes, SHA-256 `b30983604681025057b2ab375dc9fb5808d496f672807ff546957f26e8f3b0b1`).
  - agenttrace v0.10.1 (`agenttrace-linux-amd64`, `11,721,312` bytes, SHA-256 `3f0159f2eca56717cc5e76a317e495b464fbdc5c9f2610665ef574c6a6d311b6`).
  - CodeBurn v0.9.28 installed via `npm install --no-save codeburn@0.9.28` into a scratch prefix (`node_modules` logical file size `46,544,948` bytes, excluding the Node.js runtime).
- **Synthetic corpus and parity check:** 100 synthetic Claude Code session JSONL files (60 user/assistant turn pairs each, 6,000 replies, 4,770,000 input tokens, 777,000 output tokens, 14,832,000 cache-read tokens, 20,000 cache-creation tokens, 20,399,000 total tokens, 22,576,200 bytes; zero real user data). Before timing, all 3 tools were verified offline against the exact ground-truth session count (100, 0 skipped), reply count (6,000, 0 skipped) and token totals.
- **Commands:**
  - BigSister: `bigsister all --since 2026-12-01 --agent claude --claude-root <home>/.claude/projects --json`
  - agenttrace: `agenttrace -f json -d <home>/.claude/projects --overview`
  - CodeBurn: `codeburn report --period all --provider claude --format json` (with `HOME=<home>`)
- **Isolation and timing:** each trial ran inside an offline network namespace (`unshare -n`) under a fresh C `vfork` + `wait4` supervisor so `ru_maxrss` never carried peaks across runs. All tool cache and config directories under `<home>` were wiped before every timed scan trial. Cold `--version` dropped the Linux page cache (`sync; echo 3 > /proc/sys/vm/drop_caches`) before each of 5 interleaved trials; warm `--version` discarded 1 run and took 10 interleaved trials; corpus scans discarded 1 run and took 5 interleaved trials.
- **Pre-registered manifest SHA-256:** `78ea4c705879aa2b58ac9edebcbc0493f692237f09c75b4876a90b2a3c1eea7d`.
- To reproduce the 15 December measurements, use `bench/run.sh` and the `bench/codeburn/` files from [commit `f53115cf`](https://github.com/yungSNAT/BigSister/tree/f53115cf7/bench). The December run used CodeBurn v0.9.28. The current lockfile installs v0.9.29. The tables above still show the measured versions.
- Run `bench/run.sh <work-dir>` on Linux x86-64 with curl, GCC, static libc, Cargo, `sudo` and `unshare`. The script checks the SHA-256 digests of BigSister v0.6.1, agenttrace v0.11.0 and Node.js v22.23.5. `npm ci` verifies CodeBurn and its dependencies against `bench/codeburn/package-lock.json`. The script writes the corpus (`bench-kit corpus`, byte for byte the re-check's), builds the supervisor (`bench/sup.c`), then as root in a network namespace with no interfaces checks each tool's session and token counts, and reply counts where reported, against the corpus (`bench-kit parity`), times the 6 timed rows and prints a results table with a verdict (`bench-kit table`). Before each cold trial it flushes only the file systems holding the work folder and `/usr` (`sync -f`), then drops the page cache, so the work folder must be on disk-backed storage, not tmpfs, and writable only by its owner.

## Caveats

- BigSister runs all built-in waste and failure detectors in one pass (`bigsister all`); agenttrace runs its fleet overview scan (`agenttrace --overview`); CodeBurn produces a cost and usage report (`codeburn report --format json`).
- Comparisons are published only when BigSister wins every pre-registered scored row.
