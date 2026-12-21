# Worked synthetic usage diffs

`bigsister diff` compares aggregate transcript metrics across 2 session folders, `START..END` time windows or saved baselines. A diff records what changed in the scanned transcripts; token, cache and dollar deltas alone cannot separate an instruction or hook edit from changes in task mix, session count, model choice, cache lifetime, skipped records or which agents ran.

Both worked runs below were captured with unmodified `bigsister` v0.10.0 (annotated tag `v0.10.0`, commit `e63a41cd6a268a72f0b01194a2892b5cdb4ae8c3`, `--version`: `bigsister 0.10.0`, bundled pricing table read on 9 December 2026 in [`src/prices.json`](../src/prices.json)). Every transcript scanned is a synthetic fixture shipped in this repository (zero real user data), and neither run compares a controlled instruction change.

## Source limits in `bigsister diff`

`bigsister diff` runs 5 detectors (`models`, `cache`, `rereads`, `polls` and `schemas`). Each metric row covers only the agents its underlying detector reads at commit `e63a41cd`:

| Diff rows | Underlying detector | Agents read |
| --- | --- | --- |
| `turns`, `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_write_tokens`, `cache_hit_pct`, `input_usd_est` | `models` | Claude Code, Cursor, GitHub Copilot (CLI, VS Code and App), Hermes Agent / Reformed Agent, OpenClaw, OTLP |
| `sub_ttl_cache_busts`, `sub_ttl_bust_usd_est` | `cache` | Claude Code only |
| `compactions`, `extreme_compactions`, `compaction_thrashing`, `reread_tokens_est` | `rereads` | Claude Code, Codex, pi, OpenCode, Qwen Code |
| `poll_tokens_est`, `truncation_reruns` | `polls` | Claude Code, Codex, pi, OpenCode, Gemini CLI, Qwen Code, Antigravity (desktop and CLI), Cline |
| `idle_schema_tokens_est` | `schemas` | Claude Code only |
| `waste_tokens_est`, `waste_usd_est` | `polls`, `rereads`, `schemas` | Sum of `poll_tokens_est`, `reread_tokens_est` and `idle_schema_tokens_est` (estimates can overlap, as in `ranked`, and are priced once as uncached input) |

Additional accounting boundaries apply on every run:

- **Floor totals and suppressed percentages:** replies missing required `models` fields count under `before skipped replies` / `after skipped replies`, and replies whose model has no active price (or a tiered model missing prompt size) count under `before unpriced replies` / `after unpriced replies`. Either makes `input_usd_est` a floor; any unpriced reply on either side sets `input usd delta pct` and `usd token divergence pp` to `-` (`null` in JSON) rather than printing a distorted dollar percentage.
- **Folder targets vs time windows:** session-folder targets scan every timestamp inside each folder (ignoring `--since`, so the banner prints `1970-01-01 00:00 +00:00` in UTC). `START..END` targets scan half-open intervals `[START, END)` and interpret bare dates at local midnight unless given RFC 3339 timestamps.
- **Unrounded percentages vs cent-rounded display:** `delta pct` divides unrounded internal totals, whilst dollar columns print rounded to cents, so a sub-cent baseline can display `0.0` alongside a large percentage change.

## Run 1: bundled `--sample` time windows (multi-agent, skipped replies)

Reproducible with any installed `bigsister 0.10.0` binary without a source checkout:

```bash
TZ=UTC bigsister diff 2026-11-01T00:00:00Z..2026-11-09T00:00:00Z 2026-11-09T00:00:00Z..2026-11-15T00:00:00Z --sample
```

Verbatim output at commit `e63a41cd`:

```text
bigsister 0.10.0: records since 2026-11-01 00:00 +00:00
claude: 8 files under (bundled sample) (unreadable files or folders: 0, lines skipped: 1, compressed files skipped: 0)
codex: 2 files under (bundled sample) (unreadable files or folders: 0, lines skipped: 0, compressed files skipped: 0)
pi: 2 files under (bundled sample) (unreadable files or folders: 0, lines skipped: 0, compressed files skipped: 0)
claude: 8 files under (bundled sample) (unreadable files or folders: 0, lines skipped: 1, compressed files skipped: 0)
codex: 2 files under (bundled sample) (unreadable files or folders: 0, lines skipped: 0, compressed files skipped: 0)
pi: 2 files under (bundled sample) (unreadable files or folders: 0, lines skipped: 0, compressed files skipped: 0)

== diff: before vs after comparison of tokens, cache hit %, cost, turns, compactions and waste ==
before: 2026-11-01T00:00:00+00:00..2026-11-09T00:00:00+00:00
after: 2026-11-09T00:00:00+00:00..2026-11-15T00:00:00+00:00
usd basis: bundled
before unpriced replies: 0
after unpriced replies: 0
before skipped replies: 25
after skipped replies: 0
input tokens delta pct: -96.44
input usd delta pct: -94.28
usd token divergence pp: 2.16

Before vs after
  metric                  before  after  delta   delta pct
  turns                        3      9      6       200.0
  input_tokens              2525     90  -2435      -96.44
  output_tokens               61     45    -16      -26.23
  cache_read_tokens         1010      0  -1010      -100.0
  cache_write_tokens        1200      0  -1200      -100.0
  cache_hit_pct             40.0    0.0  -40.0           -
  sub_ttl_cache_busts          0      0      0           -
  sub_ttl_bust_usd_est       0.0    0.0    0.0           -
  input_usd_est             0.01    0.0  -0.01      -94.28
  compactions                  2      1     -1       -50.0
  extreme_compactions          0      0      0           -
  compaction_thrashing         0      0      0           -
  reread_tokens_est            9   1000    991    11011.11
  poll_tokens_est             10   1000    990      9900.0
  truncation_reruns            0      0      0           -
  idle_schema_tokens_est      27      0    -27      -100.0
  waste_tokens_est            46   2000   1954     4247.83
  waste_usd_est              0.0   0.02   0.02  1012558.23
Note: Compares 2 session folders or half-open time windows [START, END) side by side. Delta is after minus before; delta pct is percentage change relative to before (null when before is 0, or for input usd when either side has unpriced replies).
Note: Usd token divergence pp is input usd delta pct minus input tokens delta pct: a positive gap means dollars rose faster (or fell less) than raw tokens, such as after sub-TTL cache busts. Turns, token counts, cache hit %, sub-TTL cache busts, input usd est and idle schema tokens come from Claude detectors; compactions, re-reads, polls and truncation re-runs cover every scanned agent those detectors read. Waste tokens est and waste usd est sum polls, compaction re-reads and idle schemas/skills (which can overlap, as in ranked). Before/after unpriced replies and skipped replies report Claude replies left out of input usd est; an illustration, not a bill.
Note: Floor total: unpriced or skipped Claude replies are omitted from input usd est on one or both sides, so input usd percentage change and usd token divergence pp are null when replies are unpriced.
```

What the output records without inferring cause:

- Both windows scan the same bundled sample roots (`claude`: 8 files with 1 skipped line, `codex`: 2 files, `pi`: 2 files), yet `turns` rises `+200.0%` (`3` to `9`) whilst `input_tokens` falls `-96.44%` (`2,525` to `90`) and `reread_tokens_est` rises `+11,011.11%` (`9` to `1,000`).
- `before skipped replies: 25` (`after skipped replies: 0`) omits 25 earlier Claude replies lacking required `models` fields, triggering the `Floor total` note.
- `codex` and `pi` contribute to `compactions`, `reread_tokens_est` and `poll_tokens_est`, but add `0` to `turns`, `input_tokens`, `output_tokens`, `cache_*`, `input_usd_est` and `idle_schema_tokens_est`.
- `waste_usd_est` shows `0.0` to `0.02` alongside `+1,012,558.23%` because the displayed `0.0` is rounded to cents whilst the percentage divides by the unrounded sub-cent baseline.
- No instruction file changed between the 2 windows; different synthetic transcripts simply carry timestamps in each range.

## Run 2: synthetic Claude folders (unpriced replies and pricing basis)

Reproducible from a source checkout at commit `e63a41cd6a268a72f0b01194a2892b5cdb4ae8c3`:

```bash
TZ=UTC bigsister diff tests/fixtures/models tests/fixtures/models-tiers --agent claude
```

Verbatim output at commit `e63a41cd`:

```text
bigsister 0.10.0: records since 1970-01-01 00:00 +00:00
claude: 6 files under tests/fixtures/models (unreadable files or folders: 0, lines skipped: 0, compressed files skipped: 0)
claude: 4 files under tests/fixtures/models-tiers (unreadable files or folders: 0, lines skipped: 0, compressed files skipped: 0)

== diff: before vs after comparison of tokens, cache hit %, cost, turns, compactions and waste ==
before: tests/fixtures/models
after: tests/fixtures/models-tiers
usd basis: bundled
before unpriced replies: 1
after unpriced replies: 0
before skipped replies: 1
after skipped replies: 0
input tokens delta pct: -90.71
input usd delta pct: -
usd token divergence pp: -

Before vs after
  metric                   before   after     delta  delta pct
  turns                         8       5        -3      -37.5
  input_tokens            4853001  451000  -4402001     -90.71
  output_tokens              6020       5     -6015     -99.92
  cache_read_tokens       4500000       0  -4500000     -100.0
  cache_write_tokens       350000       0   -350000     -100.0
  cache_hit_pct             92.73     0.0    -92.73          -
  sub_ttl_cache_busts           1       0        -1     -100.0
  sub_ttl_bust_usd_est       1.56     0.0     -1.56     -100.0
  input_usd_est              3.82    0.39     -3.42          -
  compactions                   0       0         0          -
  extreme_compactions           0       0         0          -
  compaction_thrashing          0       0         0          -
  reread_tokens_est             0       0         0          -
  poll_tokens_est               0       0         0          -
  truncation_reruns             0       0         0          -
  idle_schema_tokens_est        0       0         0          -
  waste_tokens_est              0       0         0          -
  waste_usd_est               0.0     0.0       0.0          -
Note: Compares 2 session folders or half-open time windows [START, END) side by side. Delta is after minus before; delta pct is percentage change relative to before (null when before is 0, or for input usd when either side has unpriced replies).
Note: Usd token divergence pp is input usd delta pct minus input tokens delta pct: a positive gap means dollars rose faster (or fell less) than raw tokens, such as after sub-TTL cache busts. Turns, token counts, cache hit %, sub-TTL cache busts, input usd est and idle schema tokens come from Claude detectors; compactions, re-reads, polls and truncation re-runs cover every scanned agent those detectors read. Waste tokens est and waste usd est sum polls, compaction re-reads and idle schemas/skills (which can overlap, as in ranked). Before/after unpriced replies and skipped replies report Claude replies left out of input usd est; an illustration, not a bill.
Note: Floor total: unpriced or skipped Claude replies are omitted from input usd est on one or both sides, so input usd percentage change and usd token divergence pp are null when replies are unpriced.
```

What the output records without inferring cause:

- Single-agent folder scope (`--agent claude`) compares 6 synthetic files against 4 synthetic files; `turns` falls `-37.5%` (`8` to `5`), `input_tokens` falls `-90.71%` (`4,853,001` to `451,000`), `cache_hit_pct` moves from `92.73` to `0.0` and `sub_ttl_cache_busts` moves from `1` (`$1.56` est.) to `0`.
- `before unpriced replies: 1` and `before skipped replies: 1` trigger `Floor total` and suppress `input usd delta pct` and `usd token divergence pp` to `-` (`null` in JSON), so BigSister refuses to compute a percentage across an unpriced reply.
- Every compaction, re-read, poll and idle-schema row is `0` because these fixture folders hold reply-usage records without tool-call or compaction fixtures; zero waste rows show absence of those events in the corpus, not that a rule prevented them.
- Re-running the exact same 2 folders with `--usd-per-mtok 3` (changing only the pricing basis, with zero transcript changes) clears `before unpriced replies` to `0` and reports `input_usd_est` `2.34` to `1.35` (`-42.22%`) against `input_tokens` `-90.71%` (`usd token divergence pp: 48.49`). Dollars fall less than half as far as raw tokens because `before` is 92.73% low-rate cache reads whilst `after` is 100% uncached input.

## Reading diffs without inferring cause

A `bigsister diff` report observes aggregate transcript changes only. On its own, it cannot separate an instruction, skill or hook change from:

- **Workload shifts:** different tasks, repositories, session counts or prompt sizes on each side.
- **Model, tier and pricing changes:** model switches, prompt-size tier crossings, pricing-option changes (`--prices` or `--usd-per-mtok`) or unpriced and skipped replies turning `input_usd_est` into a floor.
- **Cache timing and expiry:** idle gaps past 5-minute or 1-hour cache lifetimes, sub-TTL cache busts and shifts in cache-read share that decouple dollar deltas from raw token deltas.
- **Source coverage differences:** work shifting between agents that `models`, `cache` or `schemas` read and agents that contribute only to `rereads` or `polls`.

When testing an instruction or hook edit, hold the task set, `--agent` scope, model settings and pricing basis fixed across repeated runs, inspect `lines skipped`, `skipped replies` and `unpriced replies`, and corroborate aggregate deltas with the underlying sections (`startup`, `context`, `cache`, `models`, `rereads` and `polls`).
