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

## Caveats

- BigSister runs all built-in waste and failure detectors in one pass (`bigsister all`); agenttrace runs its fleet overview scan (`agenttrace --overview`); CodeBurn produces a cost and usage report (`codeburn report --format json`).
- Comparisons are published only when BigSister wins every pre-registered scored row.
