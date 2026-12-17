# Offline transcript scan benchmark

On 17 December 2026, the published `bigsister` v0.7.0 release binary (static `x86_64-unknown-linux-musl`, `7,755,176` bytes) was benchmarked head to head offline on an idle Linux x86-64 host against [agenttrace](https://github.com/luoyuctl/agenttrace) v0.11.0, [CodeBurn](https://github.com/getagentseal/codeburn) v0.9.29 and [tokscale](https://github.com/junhoyeo/tokscale) v4.26.1 over a deterministic synthetic 100-session Claude Code JSONL corpus (6,000 replies, 20,417,000 tokens, 25,742,000 bytes). BigSister won all 7 pre-registered scored rows against all 3 tools (21 of 21 head-to-head wins). In a supplementary repeat where tokscale kept its persistent disk cache across trials, BigSister's stateless scan remained 2.77x faster with 1.62x lower peak RSS.

## Results: v0.7.0 on an idle host (4 tools)

All 4 tools ran in rotating 4-way order each round inside an offline network namespace (`unshare -n`) on an idle Linux x86-64 host with NVMe storage and CPU boost disabled (`boost = 0`). Ratios divide the medians as shown so every ratio matches `bench-kit table` and can be checked directly from the table (on warm `--version`, `871.842 / 0.986 = 884.22x`; dividing unrounded medians yields `884.20x`, and all other 20 ratios match to 2 decimal places either way).

| Metric | BigSister v0.7.0 (static musl) | agenttrace v0.11.0 | CodeBurn v0.9.29 (Node.js v22.23.5) | tokscale v4.26.1 (static musl) | agenttrace / BigSister | CodeBurn / BigSister | tokscale / BigSister |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Installed payload (bytes) | 7,755,176 | 12,872,280 | 48,454,527 (`node_modules`, excl. Node.js) | 32,479,280 | 1.66x | 6.25x | 4.19x |
| Cold `--version`, median (range), ms | 12.864 (11.745 to 16.645) | 29.040 (28.546 to 33.869) | 1,296.646 (1,283.470 to 1,329.340) | 22.914 (21.802 to 28.267) | 2.26x | 100.80x | 1.78x |
| Cold `--version`, peak RSS median, KiB | 996 | 5,772 | 164,020 | 3,636 | 5.80x | 164.68x | 3.65x |
| Warm `--version`, median (range), ms | 0.986 (0.571 to 1.061) | 3.716 (1.994 to 3.834) | 871.842 (851.857 to 908.027) | 3.692 (2.239 to 3.864) | 3.77x | 884.22x | 3.74x |
| Warm `--version`, peak RSS median, KiB | 932 | 6,028 | 163,826 | 3,844 | 6.47x | 175.78x | 4.12x |
| 100-session JSONL scan, warm median (range), ms | 36.729 (34.801 to 40.316) | 103.598 (100.674 to 108.857) | 1,913.371 (1,846.282 to 1,951.513) | 485.142 (455.910 to 539.318) | 2.82x | 52.09x | 13.21x |
| 100-session JSONL scan, peak RSS median, KiB | 10,344 | 16,224 | 222,388 | 22,860 | 1.57x | 21.50x | 2.21x |

### Supplementary warm-cache measurement for tokscale

Unlike BigSister, tokscale writes a persistent source cache at `~/.config/tokscale/cache/source-message-cache-v2`. In the primary table above, every tool's cache and config directories under `HOME` were wiped before each timed scan. To check whether cache wiping hid a warm-cache advantage for tokscale, 5 additional tokscale scan trials ran (after one warm-up trial) without wiping its cache:

- tokscale v4.26.1 warm-cache repeat (5 trials, no wipe): median `101.811` ms (range `99.718` to `107.941` ms), peak RSS median `16,792` KiB (range `16,536` to `16,904` KiB).
- Against BigSister v0.7.0's full stateless scan (`36.729` ms, `10,344` KiB), BigSister remained 2.77x faster with 1.62x lower peak RSS even without a disk cache.

### Artefacts, parity and host state (17 December 2026)

Every artefact was downloaded fresh and checksum-verified before timing:

- BigSister v0.7.0 (annotated tag `ead2404ebb73641a3f4fcd1672f6c3e8ee216b76`, commit `20fed2530dd7fb076aea7aaf07e7b7c7de7f0652`, `--version`: `bigsister 0.7.0`): release archive `bigsister-0.7.0-x86_64-unknown-linux-musl.tar.gz` (`3,534,410` bytes, SHA-256 `9c8a6fb73f9ba9e7a506b3cf124fb251281528974fa4a3e4e3511ff5294304d7`) verified against the release `SHA256SUMS` (SHA-256 `33f21f85d7abe1dee287ad83acfab20b8c38f48fe2e8f08e56e7ffc20f19b811`); extracted static musl binary `bigsister` (`7,755,176` bytes, SHA-256 `82ea024f03f2b74465ce6456a5a281105d9ed5b678b488e91cd3125d3257a2ae`).
- agenttrace v0.11.0 (`agenttrace-linux-amd64`, `--version`: `agenttrace v0.11.0`): `12,872,280` bytes, SHA-256 `be0d47bccc3dc1509697703c33c5d6df1732c00f16b6bd9ae874360e9e4c587a`.
- CodeBurn v0.9.29 (`--version`: `0.9.29`): installed via `npm install --ignore-scripts --no-audit --no-fund --loglevel=error` (166 locked packages, `node_modules` `48,454,527` regular-file bytes excluding Node.js) on pinned Node.js v22.23.5 (`node-v22.23.5-linux-x64.tar.xz`, SHA-256 `cdeb8670a0c81f51b4dc4ac61919f9b1ad917b304bf8221eb939570663d240f8`).
- tokscale v4.26.1 (`@tokscale/cli-linux-x64-musl@4.26.1`, `--version`: `tokscale 4.26.1`): npm tarball (`13,760,508` bytes, SHA-256 `d7a0a1fac293cb73d3793d106003a368af8aed2976bf1dc1a53293468db292ce`); prebuilt static musl ELF binary extracted and invoked directly without a Node.js wrapper (`32,479,280` bytes, SHA-256 `5bc3bb84b87568878ac6993c698e541c4d4458ecfa54fbd1c6b9e7cc4c6622c1`).

The corpus was generated by BigSister v0.7.0's unmodified `bench-kit corpus`: 100 Claude Code JSONL sessions of 60 user and assistant turn pairs each, 6,000 replies, 25,742,000 bytes, with 4,770,000 input, 777,000 output, 14,850,000 cache-read and 20,000 cache-creation tokens (20,417,000 tokens in total; zero real user data). Before timing, offline parity passed across all 4 tools on all 4 token buckets (20,417,000 tokens in total, with all `undatedTokens` fields at zero for tokscale), across 3 tools on session count (100 sessions with none skipped for BigSister, agenttrace and CodeBurn; `tokscale models --json` omits session counts) and across 3 tools on reply count (6,000 replies for BigSister, CodeBurn and tokscale; `agenttrace --overview` omits reply counts). All 88 primary trial rows and all 6 supplementary warm-cache rows exited with wait status `0` and `0` bytes of standard error.

Host conditions during the 17 December run: Linux x86-64 (AMD Ryzen 7 4800H, 16 threads, 30.75 GiB RAM, CachyOS Linux `7.3.8-1-cachyos`, NVMe SSD, CPU boost disabled at `boost = 0`). Pre-timing 1-minute load was `0.66` (`0.66 1.45 4.00` at timing start; `1.88 1.64 3.95` afterwards from the benchmark itself). CPU `Tctl` rose from `38.6°C` at timing start to `40.6°C` afterwards (peak `40.75°C`); NVMe `Composite` rose from `25.9°C` to `26.9°C`.

## Method

All runs used the same Linux x86-64 machine (AMD Ryzen 7 4800H, 16 threads, 30.75 GiB RAM, CachyOS Linux 7.3.8, NVMe SSD, Node.js v22.23.5). Binaries and corpus files were placed on disk-backed storage (never tmpfs). Each trial ran inside an offline network namespace (`unshare -n`) under a fresh static C `vfork` + `wait4` supervisor (`bench/sup.c`, compiled with GCC `16.2.1 20261122 -O2 -static` for the 17 December run) so `ru_maxrss` never carried peaks across runs.

Commands timed:

- BigSister: `bigsister all --since 2026-12-01 --agent claude --claude-root <home>/.claude/projects --json`
- agenttrace: `agenttrace -f json -d <home>/.claude/projects --overview`
- CodeBurn: `node <codeburn>/node_modules/codeburn/dist/cli.js report --period all --provider claude --format json` (with `HOME=<home>`)
- tokscale: `tokscale models -c claude --since 2026-12-01 --offline --json --no-spinner --home <home>`

For the 14, 15 and 17 December runs, tools ran in rotating order each round, and cold `--version` flushed the work folder and `/usr` (`sync -f . /usr`) and dropped the Linux page cache (`echo 3 > /proc/sys/vm/drop_caches`) before each individual tool trial across 5 rounds. On the 12 December baseline, cold `--version` ran `sync; echo 3 > /proc/sys/vm/drop_caches` before each of 5 interleaved rounds. Warm `--version` discarded trial 0 and kept 10 interleaved trials; corpus scans wiped all tool cache and config directories under `<home>` before every trial, discarded trial 0 and kept 5 interleaved trials. Initial 12 December pre-registered manifest SHA-256: `78ea4c705879aa2b58ac9edebcbc0493f692237f09c75b4876a90b2a3c1eea7d`.

To reproduce the 3-tool comparison locally, run `bench/run.sh <work-dir>` on Linux x86-64 with curl, GCC, static libc, Cargo, `sudo` and `unshare`. The script checks the SHA-256 digests of BigSister v0.6.1, agenttrace v0.11.0 and Node.js v22.23.5, verifies CodeBurn and its dependencies with `npm ci` against `bench/codeburn/package-lock.json` (which currently pins v0.9.29), writes the 25,742,000-byte corpus (`bench-kit corpus`), builds the supervisor (`bench/sup.c`), then as root in an offline network namespace checks parity (`bench-kit parity`), times the 6 timed rows and prints a results table with a verdict (`bench-kit table`). Put `<work-dir>` on disk-backed storage, writable only by its owner. To reproduce the 15 December measurements with CodeBurn v0.9.28, use `bench/run.sh` and `bench/codeburn/` from [commit `f53115cf`](https://github.com/yungSNAT/BigSister/tree/f53115cf7/bench). The 17 December 4-tool run used BigSister v0.7.0's `bench-kit corpus`, `bench-kit parity` and `bench/sup.c` supervisor with the published v0.7.0 binary, agenttrace v0.11.0, CodeBurn v0.9.29 and the extracted static musl tokscale v4.26.1 binary in 4-way rotating order, alongside a parity check for tokscale and the 5-trial no-wipe repeat.

## Caveats

- BigSister runs all built-in waste and failure detectors in one pass (`bigsister all`); agenttrace runs its fleet overview scan (`agenttrace --overview`); CodeBurn produces a cost and usage report (`codeburn report --format json`); tokscale produces a model usage report (`tokscale models --offline --json`).
- Comparisons are published only when BigSister wins every pre-registered scored row.

## Earlier runs

### Re-check against agenttrace v0.11.0

On 15 December 2026 the same `bigsister` v0.6.1 binary was re-checked with `bench/run.sh` against agenttrace v0.11.0 (`agenttrace-linux-amd64`, `12,872,280` bytes, SHA-256 `be0d47bccc3dc1509697703c33c5d6df1732c00f16b6bd9ae874360e9e4c587a`) and CodeBurn v0.9.28 (`node_modules` `46,547,943` bytes, Node.js v22.23.5) over the same 100-session corpus (6,000 replies, 20,417,000 tokens, 25,742,000 bytes). Parity passed across all 3 tools, and BigSister again won all 7 pre-registered rows against both tools. Load was `7.11 6.43 7.43` before timing and `6.91 6.87 7.49` afterwards on the same Linux x86-64 machine.

| Metric | BigSister v0.6.1 (static musl) | agenttrace v0.11.0 | CodeBurn v0.9.28 (Node.js v22.23.5) | agenttrace / BigSister | CodeBurn / BigSister |
| --- | ---: | ---: | ---: | ---: | ---: |
| Installed payload (bytes) | 7,644,584 | 12,872,280 | 46,547,943 (`node_modules`, excl. Node.js) | 1.68x | 6.09x |
| Cold `--version`, median (range), ms | 214.602 (86.008 to 332.947) | 255.468 (70.228 to 1,348.728) | 7,434.810 (6,053.013 to 15,699.402) | 1.19x | 34.64x |
| Cold `--version`, peak RSS median, KiB | 1,024 | 5,740 | 155,212 | 5.61x | 151.57x |
| Warm `--version`, median (range), ms | 1.008 (0.599 to 1.195) | 2.127 (2.002 to 3.763) | 880.560 (846.606 to 919.328) | 2.11x | 873.57x |
| Warm `--version`, peak RSS median, KiB | 960 | 5,984 | 154,308 | 6.23x | 160.74x |
| 100-session JSONL scan, warm median (range), ms | 32.637 (32.304 to 41.071) | 116.404 (106.337 to 132.731) | 4,236.246 (2,545.683 to 5,194.762) | 3.57x | 129.80x |
| 100-session JSONL scan, peak RSS median, KiB | 9,360 | 16,328 | 217,668 | 1.74x | 23.26x |

### Re-check on the v0.6.1 release

On 14 December 2026 the released `bigsister` v0.6.1 was run on the same machine against the same agenttrace v0.10.1 binary and CodeBurn v0.9.28, over a corpus regenerated in the shape of the first run: 100 sessions of 60 user and assistant turn pairs, 6,000 replies, 4,770,000 input, 777,000 output, 14,850,000 cache-read and 20,000 cache-creation tokens (20,417,000 in total), 25,742,000 bytes. All 3 tools reported 100 sessions (none skipped) and these token totals; BigSister and CodeBurn also reported 6,000 replies (agenttrace's overview has no reply count). BigSister won all 7 rows against both tools.

| Metric | BigSister v0.6.1 (static musl) | agenttrace v0.10.1 | CodeBurn v0.9.28 (Node.js v22.23.5) | agenttrace / BigSister | CodeBurn / BigSister |
| --- | ---: | ---: | ---: | ---: | ---: |
| Installed payload (bytes) | 7,644,584 | 11,721,312 | 46,545,788 (`node_modules`, excl. Node.js) | 1.53x | 6.09x |
| Cold `--version`, median (range), ms | 23.259 (21.542 to 24.157) | 37.660 (34.772 to 42.340) | 1,488.332 (1,440.690 to 1,514.625) | 1.62x | 63.99x |
| Cold `--version`, peak RSS median, KiB | 1,024 | 5,548 | 152,496 | 5.42x | 148.92x |
| Warm `--version`, median (range), ms | 1.051 (0.563 to 1.100) | 3.515 (1.970 to 3.895) | 846.865 (828.335 to 858.104) | 3.34x | 805.77x |
| Warm `--version`, peak RSS median, KiB | 960 | 5,700 | 153,564 | 5.94x | 159.96x |
| 100-session JSONL scan, warm median (range), ms | 33.596 (29.111 to 45.249) | 49.535 (45.191 to 50.222) | 1,931.606 (1,916.807 to 1,986.099) | 1.47x | 57.50x |
| 100-session JSONL scan, peak RSS median, KiB | 10,800 | 29,504 | 216,332 | 2.73x | 20.03x |

Artefacts: `bigsister-0.6.1-x86_64-unknown-linux-musl.tar.gz` from the v0.6.1 release, checked against its `SHA256SUMS` (binary SHA-256 `9778d7d9406f2ee9a8bdf7223b7d4e9342a34bd1939a470356500e70ec3ac613`); agenttrace v0.10.1 checked against the SHA-256 below; CodeBurn installed with `npm install --no-save --ignore-scripts codeburn@0.9.28`, whose `node_modules` came to 46,545,788 bytes. Load was `0.92 2.77 3.52` before timing and `1.33 2.67 3.46` afterwards; an earlier pass the same day, with load rising from `1.38` to `3.22`, also gave BigSister the better median on all 7 rows against both tools.

### Baseline run (12 December 2026)

On 12 December 2026, `bigsister` (`main` commit `93779de1a6feea812f85353ad74fe237bbb45bfb`, built with `cargo build --locked --release --target x86_64-unknown-linux-musl`, `7,795,120` bytes, SHA-256 `b30983604681025057b2ab375dc9fb5808d496f672807ff546957f26e8f3b0b1`) was benchmarked head to head offline against agenttrace v0.10.1 (`agenttrace-linux-amd64`, `11,721,312` bytes, SHA-256 `3f0159f2eca56717cc5e76a317e495b464fbdc5c9f2610665ef574c6a6d311b6`) and CodeBurn v0.9.28 (`npm install --no-save codeburn@0.9.28`, `node_modules` logical file size `46,544,948` bytes excluding Node.js) over 100 synthetic Claude Code sessions (60 user and assistant turn pairs each, 6,000 replies, 4,770,000 input, 777,000 output, 14,832,000 cache-read and 20,000 cache-creation tokens, 20,399,000 total tokens, 22,576,200 bytes; zero real user data). Load average was `1.28 0.95 1.03` before timing and `1.62 1.07 1.06` afterwards. All 3 tools passed offline parity on 100 sessions (0 skipped), 6,000 replies (0 skipped) and token totals, and BigSister won every pre-registered scored row against both tools.

#### Results: BigSister vs agenttrace v0.10.1

| Metric | BigSister (`93779de1`, static musl) | agenttrace v0.10.1 | Ratio (agenttrace / BigSister) |
| --- | ---: | ---: | ---: |
| Installed payload (bytes) | 7,795,120 | 11,721,312 | 1.50x |
| Cold `--version`, median (range), ms | 26.126 (25.020 to 28.663) | 34.495 (33.367 to 35.707) | 1.32x |
| Cold `--version`, peak RSS median, KiB | 1,672 | 5,668 | 3.39x |
| Warm `--version`, median (range), ms | 1.003 (0.585 to 1.343) | 2.420 (1.959 to 3.565) | 2.41x |
| Warm `--version`, peak RSS median, KiB | 1,672 | 5,808 | 3.47x |
| 100-session JSONL scan, warm median (range), ms | 28.873 (26.144 to 39.883) | 42.556 (42.046 to 44.325) | 1.47x |
| 100-session JSONL scan, peak RSS median, KiB | 10,824 | 27,460 | 2.54x |

#### Results: BigSister vs CodeBurn v0.9.28

| Metric | BigSister (`93779de1`, static musl) | CodeBurn v0.9.28 (Node.js v22.23.5) | Ratio (CodeBurn / BigSister) |
| --- | ---: | ---: | ---: |
| Installed payload (bytes) | 7,795,120 | 46,544,948 (`node_modules`, excl. Node.js) | 5.97x |
| Cold `--version`, median (range), ms | 26.126 (25.020 to 28.663) | 1,357.272 (1,317.036 to 1,395.478) | 51.95x |
| Cold `--version`, peak RSS median, KiB | 1,672 | 148,120 | 88.59x |
| Warm `--version`, median (range), ms | 1.003 (0.585 to 1.343) | 779.264 (730.096 to 902.524) | 776.93x |
| Warm `--version`, peak RSS median, KiB | 1,672 | 148,770 | 88.98x |
| 100-session JSONL scan, warm median (range), ms | 28.873 (26.144 to 39.883) | 1,439.107 (1,417.240 to 1,469.744) | 49.84x |
| 100-session JSONL scan, peak RSS median, KiB | 10,824 | 252,132 | 23.29x |
