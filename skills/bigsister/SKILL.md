---
name: bigsister
description: Answer plain-language questions about where a coding agent's tokens went (what loads before the first message, which MCP server or tool schema costs most, whether the prompt cache keeps expiring, slow hooks, hidden test failures) by running the local bigsister CLI on the transcripts Claude Code, Codex, pi, OpenCode, Gemini CLI, Qwen Code, Antigravity, Cline, Cursor and GitHub Copilot save on this machine, the session stores Hermes Agent, Reformed Agent and OpenClaw keep, or OTLP/JSON trace files of GenAI spans.
license: Apache-2.0
metadata:
  author: yungSNAT
---

# BigSister

Use this skill when the user asks where their coding agent's usage or tokens went, why sessions cost more than expected, or how 2 session folders or time windows compare. `bigsister` must be installed (see the README's Install section); the earlier v0.1.0 release shipped as `shaphan`, which predates v0.2.0, `diff` and post-v0.2.0 forensics.

## Run it

```bash
bigsister all --json
```

This reads the last 7 days of the agents' default transcript folders and prints one JSON object (`schema_version` 2). Narrow it when the question is narrow:

- `bigsister <section> --json` runs one section: `startup`, `context`, `schemas`, `pipes`, `polls`, `rereads`, `tools`, `cache`, `models`, `hooks`, `permissions` or `contested`.
- `bigsister live --json` reports recent and active Claude Code, Codex and Antigravity sessions (`live`, `cut off`, `idle`, `unknown`), Claude rate-limit stops and the latest turn-local Codex rate-limit usage (add `--session ID` for one session or `--paths` for working folders).
- `bigsister stranded --root <dir> --json` reports dirty, unpushed or push-status-unknown Git work trees whose newest change falls within `--days` (default 3) with no live Claude Code or Codex session working in them (add `--paths` for work-tree paths and `--by-branch` for sanitised branch names).
- `bigsister diff <before> <after> --json` compares 2 session folders, `START..END` time windows or saved baseline files side by side (tokens, cache hit %, sub-TTL cache busts, cost, turns, compactions and waste).
- `bigsister baseline save <file.json> --label <name>` writes a content-free aggregate snapshot of the window (counts, estimates and the label; no paths, names or message text), so a later `diff` against it still works after transcripts are pruned.
- `--since 24h` (or `30d`, a date, or an RFC 3339 time) sets the window; `--agent claude` (or `codex`, `pi`, `opencode`, `gemini`, `qwen`, `antigravity`, `antigravity-desktop`, `antigravity-cli`, `cline`, `cursor`, `copilot-cli`, `copilot-vscode`, `copilot-app`, `hermes` (Hermes Agent or Reformed Agent), `openclaw`, `otlp`) limits it to one source; `--limit N` sets the rows per table.
- `--sample` runs on synthetic transcripts built into `bigsister`, to show the user a report before reading theirs.
- `--markdown`, `--html` and `--csv` print the same report for a pull request, a saved page or a spreadsheet instead of `--json`.
- `--share` emits an allowlisted PII-free summary (counts, percentages, totals and fixed built-in categories only; omits root paths, file paths, session ids, Git branches, tool/MCP/skill/hook names, command verbs and model ids); `bigsister handoff` exports a compact redacted Markdown session handoff summary through the same allowlist (refusing `--paths`, `--by-branch` and `--by-folder`).
- `--on-write` prints the report again each time a session writes to a file it reads, until Ctrl-C stops it, so use it only when the user wants to watch a session as it runs: it does not end on its own, and a closed output ends it only at the next report. A SQLite session store is refused whilst its write-ahead log holds records, so such a session cannot be watched whilst its agent runs. `--on-write-interval SECONDS` sets the time between checks (2 by default, 1 at least). It does not go with `--sample`, `--prices-update`, `--csv`, `--html`, `--fail-on`, `--min-files`, `live`, `stranded`, `diff`, `baseline` or `completions`.
- For CI: `--fail-on SECTION=COUNT` exits 3 when a section has more findings than COUNT, and `--min-files N` exits 4 when fewer than N transcript files hold a record in the window (it outranks `--fail-on`); `diff --fail-on-delta METRIC=PCT` exits 3 when a diff metric rises by more than PCT percent, rises from 0 or cannot be evaluated.

If none of the folders exists, it exits 1 and names what is missing. If `records_scanned` is `false`, no record fell in the window: every section's zeros mean nothing was read, not that nothing was wasted, so say that and widen `--since` or pass the right folder; pass the right folder with `--claude-root`, `--codex-root`, `--pi-root`, `--opencode-root`, `--gemini-root`, `--qwen-root`, `--antigravity-root`, `--antigravity-cli-root`, `--cline-root`, `--cursor-root`, `--copilot-cli-root`, `--copilot-vscode-root`, `--copilot-app-root`, `--hermes-root` or `--openclaw-root`. OTLP trace files are read only from a folder given with `--otlp-root`.

## Which section answers which question

The JSON holds `roots` (what was scanned, with lines skipped), `since` and `detectors`, keyed by section; each section has a `summary`, `tables` (each a `title` and `rows`) and `notes`.

| Question | Section | Look at |
|---|---|---|
| Where did my usage go? | `ranked` (in `all` only) | Rows by `waste_usd_est`: polls' output, re-reads after compactions, idle tool schemas and unused skills |
| What loads before my first message? | `startup` | `summary.median_total_chars` and the 'By source' table (instruction files, hook output, listings, tool schemas, MCP instructions) |
| Which MCP server costs most? | `context` | The 'By MCP server' table, by `est_input_tokens` (needs the request log recent Claude Code versions write) |
| Which tools or skills load but are never used? | `schemas` | Rows by `idle_chars`, `idle_tokens_est` and `idle_usd_est`, against `sessions_loaded` and `sessions_called` |
| Is my cache expiring? | `cache` | `summary.idle_rebuild_share` and `idle_rebuilds`; the table splits write tokens by `cause` and highlights sub-5-minute cache busts; the 'Cache rebuild reasons' table says why caches were rebuilt, and `abnormal_rebuilds` counts rebuilds large against the session's earlier cache reads (`median_prior_cache_read_tokens`) |
| Which model or subagent costs most? | `models` | Input and output costs (`input_usd_est`, `output_usd_est`) by model, effort and subagent type, with `unpriced_replies` and `unpriced_output_tokens` for what has no price; `subagent_sessions_on_top_model` |
| Which day cost most? | `models --by-day` | The by-day table, latest first |
| Which account costs most? | `models --by-folder --claude-root A --claude-root B` | The by-folder table, one row for each account's config folder |
| Which tool results are largest or keep erroring? | `tools` | Per tool calls, result characters, errors, cascades and retry churn |
| Is the agent polling or re-reading files? | `polls`, `rereads` | Repeated commands (back-off sleeps aside) after failures or truncated outputs; compaction health (`post_pre_ratio`, thrashing, churn), post-compaction re-reads and `unchanged_rereads` |
| Are known test, build or lint failures hidden? | `pipes` | Known runners piped into a filter without `pipefail`; `exit_masked_showed_an_error`; `failed_then_neither_rerun_nor_mentioned` (Claude Code and Codex only) |
| Are hooks slow? | `hooks` | Runs, cancellations, timeouts and median, p90 and max milliseconds by hook |
| What did hooks, auto mode or rules block? | `permissions` | `summary.blocked` and the `blocked_by_*` counts, which sum to it; the 'By tool' table; `tool_results_without_decision` counts results from versions that recorded none |
| Did 2 sessions write the same file at once? | `contested` | `summary.contested_files` and `contested_writes`; the 'By agent' table (with `--paths`, each contested path) |
| How did 2 windows, folders or baselines compare? | `diff <before> <after>` | Side-by-side deltas for tokens, cache hit %, sub-TTL cache busts, cost, turns, compactions and waste |
| Which agent sessions are live, cut off or rate-limited? | `live` | `summary.live`, `cut_off`, `limit_stops`, `codex_limit_used_percent` and per-session state without prompt or reply text |
| Which dirty, unpushed or push-status-unknown Git work trees have no live session? | `stranded --root DIR` | `summary.unattended_trees`, `attended_trees`, `push_status_unknown_trees` and (with `--paths`) unattended work trees newest change first |
| How do I export a PII-free summary or redacted session handoff? | `handoff` or `--share` | Allowlisted counts, percentages, totals and fixed built-in categories only (zero paths, roots, session ids, branches or tool/MCP/skill/hook/model names) |

Most sections cover Claude Code only; `bigsister --help` lists the agents each one reads.

## Reading the numbers

Fields ending `_tokens_est` are characters divided by 4; the `_usd_est` fields beside them price them once as uncached input at the bundled prices (`usd_basis` says which basis). In `cache` and `models`, `_usd_est` fields price recorded tokens instead: uncached input, cache writes and cache reads each at their own rate, and in `models` `output_usd_est` at the output rate. They are estimates for ranking, not a bill. Say so when you report them, and quote the section and field each figure comes from.

## Privacy

`bigsister` reads only local transcripts, makes no network call unless given `--prices-update` (one anonymous fetch of a public price file) and never prints message text, tool inputs or tool outputs. Output holds names, paths, counts, sizes and times; paths under the home folder start with `~`. Re-read and contested file paths, `live` session working folders and `stranded` work-tree paths appear only with `--paths`, and Git branch names only with `--by-branch`, so add those only when the user asks. Ask the user to read the output before sharing it.

## What it does not do

- It is not a usage or bill tracker: every dollar figure is an estimate from token counts and prices, none read from a bill.
- It changes nothing: it does not edit settings, remove MCP servers or skills, or fix hooks. Suggest changes and let the user make them.
- It reads only transcript formats it knows; it skips lines it cannot parse and reports how many in `roots`.
