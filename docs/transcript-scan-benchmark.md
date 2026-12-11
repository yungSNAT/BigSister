# Offline transcript scan benchmark

On 12 December 2026, `bigsister` v0.5.0 was benchmarked head to head on Linux x86-64 against
[CodeBurn](https://github.com/getagentseal/codeburn) v0.9.28 over a deterministic synthetic
100-session Claude Code JSONL corpus (6,000 replies, 20,417,000 tokens, 26,042,000 bytes).
BigSister won every pre-registered scored row: 6.4x smaller than the rival's `node_modules` alone
(excluding Node.js), 78.8x faster cold `--version`, 298.6x faster warm `--version`, 6.2x faster
scanning all 100 sessions offline and 2.4x lower scan peak RSS.

## Results

| Metric | BigSister v0.5.0 | CodeBurn v0.9.28 (Node.js v22.23.5) | Ratio (CodeBurn / BigSister) |
| --- | ---: | ---: | ---: |
| Installed payload (bytes) | 7,228,960 | 46,544,948 (`node_modules`, excl. Node.js) | 6.4x |
| Cold `--version`, median (range), ms | 16.618 (14.943 to 19.981) | 1,309.291 (1,284.024 to 1,320.543) | 78.8x |
| Cold `--version`, peak RSS median, KiB | 8,436 | 154,048 | 18.3x |
| Warm `--version`, median (range), ms | 2.507 (2.034 to 2.944) | 748.577 (716.431 to 769.352) | 298.6x |
| Warm `--version`, peak RSS median, KiB | 8,380 | 155,638 | 18.6x |
| 100-session JSONL scan, warm median (range), ms | 235.587 (228.172 to 239.305) | 1,449.327 (1,394.014 to 1,459.704) | 6.2x |
| 100-session JSONL scan, peak RSS median, KiB | 115,128 | 271,356 | 2.4x |

## Method

- **Machine:** Linux x86-64 (AMD Ryzen 7 4800H, 16 threads, 30.75 GiB RAM, CachyOS Linux 7.3.8, Node.js v22.23.5). Load average was `3.46 4.66 5.10` before timing and `2.95 4.40 5.00` afterwards.
- **Versions and artifacts:**
  - BigSister v0.5.0 (`bigsister-0.5.0-x86_64-unknown-linux-musl.tar.gz`, SHA-256 `62eea1945dc67839923b383e84bf17787d179ccc5496577c8675bb8bd2d6e375`; standalone static binary `7,228,960` bytes).
  - CodeBurn v0.9.28 installed via `npm install --no-save codeburn@0.9.28` into a scratch prefix (`node_modules` logical file size `46,544,948` bytes, excluding the Node.js runtime).
- **Synthetic corpus and parity check:** 100 synthetic Claude Code session JSONL files (60 user/assistant turn pairs each, 6,000 replies, 4,770,000 input tokens, 777,000 output tokens, 14,850,000 cache-read tokens, 20,000 cache-creation tokens, 20,417,000 total tokens, 26,042,000 bytes; zero real user data). Before timing, both tools were verified offline against the exact ground-truth session count (100), reply count (6,000) and token totals.
- **Commands:**
  - BigSister: `bigsister all --since 2026-12-01 --agent claude --claude-root <home>/.claude/projects --json`
  - CodeBurn: `codeburn report --period all --provider claude --format json` (with `HOME=<home>`)
- **Isolation and timing:** each trial ran inside an offline network namespace (`unshare -n`) under a fresh C `vfork` + `wait4` supervisor so `ru_maxrss` never carried peaks across runs. All tool cache and config directories under `<home>` were wiped before every timed scan trial. Cold `--version` dropped the Linux page cache (`sync; echo 3 > /proc/sys/vm/drop_caches`) before each of 5 interleaved trials; warm `--version` discarded 1 run and took 10 interleaved trials; corpus scans discarded 1 run and took 5 interleaved trials.
- **Pre-registered manifest SHA-256:** `c3614c64b9396bee45add8816e791172dd04be3c3475ca0daeae4d7d0ecf455a`.

## Caveats

- BigSister runs all built-in waste and failure detectors in one pass (`bigsister all`); CodeBurn produces a cost and usage report (`codeburn report --format json`).
- Comparisons are published only when BigSister wins every pre-registered scored row; other pairings evaluated under the same manifest remain unpublished.
