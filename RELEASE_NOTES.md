# v0.14.1

Patch release reducing repeated work in request-chain and Codex call scanning, and updating the README opening, FAQ and badge layout.

## Scanning

- Memoise request chains in `context` and prune lingering Codex calls in `codex_calls` (#262).

## Documentation

- Lead the README with what BigSister does, add an FAQ and group the badges (#285).

# v0.14.0

BigSister now keeps the bundled price for each model missing from a price update. The same transcripts can produce different cost estimates from v0.13.0.

## Pricing

- `--prices-update` can use a valid file that omits some bundled models. Cache estimates also recognise more model ID formats (#279).
- Output estimates now use the rate in effect when the tokens were used. With a dated price schedule, BigSister leaves usage unpriced if it lacks a reliable timestamp (#282).
- Gemini 4 Argon uses introductory rates from 13 October to 30 November 2026 UTC and standard rates from 1 December. Earlier usage stays unpriced.

## Scanning

- `stranded` stays offline in partial clones and checks only the current repository (#279).
- Overlap detection and session hierarchy checks avoid repeated work in large transcripts (#265).

# v0.13.0

BigSister v0.13.0 adds input cost and cache breakdowns, reports verified output prices without guessing tiers from summed usage, reads Reformed Agent homes by default whilst recognising Gemini and Qwen child sessions, and tightens scan, stranded, baseline, path-prefix and detector accuracy. Report counts, cost estimates and `--fail-on` results can differ from v0.12.0 on the same transcripts.

## New since v0.12.0

- Input cost and cache breakdown (`#248`): reports now break down input costs and cache use across sessions.
- Verified output pricing (`#257`): reports verified output prices and stops guessing price tiers from summed usage.
- Reformed Agent and child session discovery (`#256`): reads Reformed Agent homes by default and recognises Gemini and Qwen child sessions.

## Changed behaviour

- Scan, stranded, baseline and path-prefix hardening (`#260`): hardens directory scans, `stranded`, `baseline` output and Windows/NT path-prefix handling.
- Tighter `rereads` tracking (`#241`, `#242`, `#244`): keeps prior reads across agent-specific lookup tools, documents when `rereads` can miss a file change and forgets unchanged reads across unresolved Codex writes.
- More accurate failure, exit-mask, truncation and Codex detection (`#243`, `#246`, `#254`, `#255`): matches reported failures to the commands that produced them, detects exit masks inside shell and SSH commands, counts only real cut notices as truncated output and judges Codex commands by what the cell and shell ran.

## Maintenance

- Dependencies, pins, badges and documentation (`#245`, `#247`, `#249`, `#250`, `#252`, `#253`, `#259`, `#264`, `#269`): refreshes Rust dependencies and pinned workflow actions, updates README badges and banners, adds Homebrew tap install instructions and updates CI pins.
- CI and refactors (`#251`, `#258`, `#261`, `#263`, `#266`, `#267`, `#268`): schedules SQLite journal mode tests independently, shards PR mutation testing dynamically, removes the unwired Codex usage accounting module and reuses `sqlite_snapshot`, `single_agent` and `TestDir`.

# v0.12.0

BigSister v0.12.0 adds rolling 5-hour UTC billing windows (`--by-block`) and the compact `bigsister statusline` readout, widens `pipes` runner, filter, error-line and quoted-wait recognition, and tightens `rereads` directory, `sed` and path normalisation. `pipes` and `rereads` counts and `--fail-on` results can differ from v0.11.0 on the same transcripts.

## New since v0.11.0

- Rolling 5-hour UTC billing windows (`#237`): `models --by-block` (and `all --by-block`) groups replies into rolling 5-hour UTC billing windows starting at the UTC hour floor of the first reply after the previous window ended, latest first (`block_start`, `block_end`, token counts, `input_usd_est`, `input_usd_share` and `unpriced_replies`), respecting `--limit`, `--usd-per-mtok`, `--prices` and `--share`.
- Compact status-bar readout (`#238`): `bigsister statusline` scans only `models` across all 8 cost-bearing sources and prints one privacy-safe status line (or one compact JSON object with `--json`) with window input-side USD estimate, total tokens, cache read percentage and the active 5-hour UTC billing block's remaining time, hourly burn rate and 5-hour projection (once at least 60 seconds have elapsed). Works with `--sample`, `--since`, `--agent`, `--prices`, `--usd-per-mtok`, `--prices-update`, `--share` and `--on-write`; rejects incompatible table and gate flags.

## Changed behaviour

- Wider `pipes` runner, filter, error-line and quoted-wait recognition (`#236`): anchors runner prefixes at command boundaries and recognises `npm run build`, `eslint`, `ruff`, `mypy` and `gradle`; adds `select-string`, `findstr`, `less` and `jq` as piped filters; recognises Python `Traceback`, `*Error:` / `*Exception:`, `fatal:`, `command not found` and `npm ERR!` failure lines; and recognises quoted poll wait arguments.
- Tighter `rereads` directory, `sed` and path normalisation (`#239`): removes `cd` from the read-only command list so changing directory clears unchanged-reread state; treats grouped `sed` in-place short flags (`-Ei`, `-ni`) as writes in both `read_targets` and `may_write`; strips leading `./` in `normalise_path`, lower-cases only Windows-shaped paths (`\`, `X:` and `/x/` MSYS prefixes normalised to `x:/`) and keeps POSIX paths case-sensitive.

## Maintenance

- Per-producer and branch concurrency cancellation in `sonar.yml` (`#235`).

# v0.11.0

BigSister v0.11.0 adds allowlisted PII-free `--share` output and the `bigsister handoff` subcommand, tightens `pipes` `pipefail` scoping and compound status-guard recognition, and adds worked synthetic usage diff examples. `pipes` counts and `--fail-on pipes=N` can differ from v0.10.0 on the same transcripts.

## New since v0.10.0

- Allowlisted PII-free `--share` mode and `bigsister handoff` (`#232`): `--share` filters metadata and every detector section through a positive allowlist across text, `--markdown`, `--json`, `--csv` and `--html`. It replaces scanned roots with `(redacted)`, drops `skipped_roots`, `home`, `unreadable_reasons`, `antigravity_hierarchy` and notes (replacing them with a single static notice), retains only numeric, boolean, null and fixed `usd_basis` enum values (`bundled`, `usd_per_mtok`, `prices_file`, `prices_update`) in section summaries, and drops any table whose string cells lie outside BigSister's 11 built-in category columns. `bigsister handoff` runs `all` (including `ranked`) through the same allowlist and exports a compact redacted Markdown session handoff by default (or sanitised `--json`, `--csv` or `--html`). Both refuse `--paths`, `--by-branch` and `--by-folder`.

## Changed behaviour

- Tighter `pipes` `pipefail` exit tracking (`#229`): `set -o pipefail` (and equivalent `shopt`/`setopt` forms) now counts as a guard only when `-e`/`errexit` is also active or when the pipeline's exit status reaches the shell's exit (`|| exit 1`, `&& ... || exit 1`, final command in the same shell). Option changes in subshells and `&&` chains stay scoped to those blocks.
- Function-body scoping and compound status guards (`#231`, `#233`): option changes inside shell function bodies (`f() { ... }`, `function f { ... }`, `f() ( ... )`) no longer leak to outer commands; arithmetic status guards (`(( PIPESTATUS[0] == 0 ))`, `(( rc == 0 ))`), `$?` reads under `pipefail`, multi-statement `if`/`elif`/`else` failure branches, `{ ... }` brace-group handlers and `&& ... || exit` chains are now recognised; shell condition prefixes (`if`, `elif`, `while`, `until`, `!`) no longer trigger `errexit` under `pipefail` unless a branch itself fails the shell.

## Documentation

- Worked synthetic usage diffs (`#230`): adds [docs/usage-diff-example.md](docs/usage-diff-example.md) showing 2 reproducible synthetic `bigsister diff` runs (instruction-only change vs mixed instruction and workload change) with non-causal framing and a detector-to-agent source matrix.

# v0.10.0

BigSister v0.10.0 adds `--on-write` to refresh reports as files change. It also changes the counts in `polls` and `pipes` and the costs in `models` and `cache`. A report or a `--fail-on` result can differ from v0.9.0 on the same transcripts.

## New since v0.9.0

- `--on-write` prints the report, then checks for changes every 2 seconds. Set `--on-write-interval` to any whole number of seconds from 1 to 3600. After detecting a change, BigSister waits for a check with no further changes or 5 consecutive checks with changes, then prints one report. Press Ctrl-C to stop (#220).
- Watch mode makes no network call and adds no dependency. It works with `--agent`, `--since`, the folder options, `--json`, `--markdown` and the price options. It rejects `--sample`, `--prices-update`, `--csv`, `--html`, `--fail-on`, `--min-files`, `live`, `stranded`, `diff`, `baseline` and `completions`.

## Changed behaviour

- Polls and retries (`#223`): PowerShell `Start-Sleep` is now read like `sleep`, so `Start-Sleep -Seconds 10; ./check` and `Start-Sleep -Seconds 30; ./check` are one repeated command and count as a poll. A command run again with a longer `timeout` limit after a result read as an error is now a retry, counted as neither a poll nor a rerun. `polls` counts can rise for PowerShell loops and fall where a timeout was raised.
- More pipe failures counted (`#221`): a failed command that ends in a search, comparison or clean-up, such as `npm test && rm -rf coverage/tmp`, now counts as failed, and `|| true` after such a chain, such as `cargo build && rm -f build.lock || true`, now counts as an exit mask. automake's `# FAIL:  2` and xunit's `[FAIL]` lines now read as failures. `if [ "${PIPESTATUS[0]}" -ne 0 ]; then false; fi` now counts as handing the status on, so that pipe is no longer flagged. `pipes` counts and `--fail-on pipes=N` can rise.
- Codex failures judged (`#224`): failures neither rerun nor mentioned were counted for Claude Code only; Codex commands with paired results are now judged by the same rule. `pipes` counts and `--fail-on pipes=N` can rise on Codex transcripts.
- Cache prices (`#225`): Claude's cache read and write prices are no longer applied to other models. A non-Claude reply that used the cache is left unpriced in `models` and `cache` unless `--prices` or `--usd-per-mtok` gives its price, which then prices reads and writes at that input price with no discount or premium. Dollar figures for such models can fall and their unpriced tokens rise. A Claude model named with a provider or regional prefix, such as `anthropic/claude-fable-5-2`, now gets Claude's cache rates.
- Option conflicts (`#222`): conflicting options given on opposite sides of the subcommand, such as `bigsister --json all --csv`, were accepted and are now refused with exit code 2, as they already were on the same side.

# v0.9.0

BigSister v0.9.0 adds a bar chart to the `ranked` section of the HTML report and makes `pipes` count a pipe as guarded only when `pipefail` is on before it or the runner's status is handed on after it, so `--fail-on pipes=N` can now fail where it passed.

## New since v0.8.0

- Ranked-section bar chart (`#190`, `#218`): `--html` draws each `ranked` row's estimated waste in US dollars as an inline SVG bar chart below the table, in the table's order and within `--limit`, without JavaScript and under the report's existing strict content security policy.

## Fixes and maintenance since v0.8.0

- Pipe guards (`#183`): `pipes` reads each command in order and judges each piped runner on its own. A runner piped into a filter counts as guarded only when `pipefail` is turned on before the pipe in the same shell, or when the command after the pipeline hands the runner's `PIPESTATUS` on by `exit`, by `return` as the last command or by a test followed by `exit`. These were guarded and are now flagged: `pipefail` turned off (`set +o pipefail`, `shopt -uo pipefail`, `unsetopt pipefail`, `setopt no_pipefail`); `pipefail` turned on only after the pipe, or only in a subshell, a command substitution, a pipeline or the background; `shopt -s pipefail` without `-o`; the word `pipefail` merely appearing, as in `echo pipefail` or `--features pipefail`; and `PIPESTATUS` printed, saved but not handed on, read before the pipe or read after another command has replaced it. `setopt PIPE_FAIL` in any case or spelling and `$pipestatus` now count as guards. `--fail-on pipes=N` can fail on transcripts where v0.8.0 passed.
- Help and skill (`#185`): `bigsister --help` and `skills/bigsister/SKILL.md` describe the current sources, `--agent` values, folder options, saved baselines, `diff`, output formats and CI gates, and a test fails if the skill drifts from `--help`.
- Tests (`#189`): add 9 tests of the `--fail-on-delta` gate's metric reading, percentage arithmetic and limit boundaries.
- README (`#217`): add a directory listing badge.

# v0.8.0

BigSister v0.8.0 adds the `live` and `stranded` subcommands, Hermes Agent and OpenClaw session adapters, and cache rebuild reasons with prior cache-read baselines.

## New since v0.7.0

- Live sessions and stranded work (`#210`): `bigsister live` reports active and recent Claude Code, Codex and Antigravity sessions from transcript tails without printing message text, tool inputs, tool outputs or conversation titles. `bigsister stranded --root DIR` finds dirty or unpushed Git work trees that no live session is working in. Session folders and work-tree paths print only with `--paths`, Git branch names only with `--by-branch`, and `--fail-on stranded=N` gates a run.
- Hermes Agent and OpenClaw adapters (`#213`): read Hermes Agent and Reformed Agent token use with `--agent hermes` (`--hermes-root`) and OpenClaw token use and tool calls with `--agent openclaw` (`--openclaw-root`) from their SQLite session stores. Both use the existing read-only snapshot with a table allowlist, and any query error gives one fixed reason, so a row's value is not quoted. The OpenCode, Copilot App, Hermes Agent and OpenClaw readers now share that behaviour.
- Cache rebuild reasons (`#209`): classify each cache rebuild as a model change, a system, prompt or tools change, a mid-history edit or rewind, a 5-minute or longer TTL expiry, or unknown, without naming a cause that timing and recorded fields cannot prove. Track the median prior cache-read baseline per session and per window, reset on compaction, and flag rebuilds that are abnormal against it. Pruned Claude Code scans report the same as unpruned scans.

## Fixes and maintenance since v0.7.0

- Benchmark kit (`#214`): create the supervisor's captured output file with mode `0600`, so only its owner can read it.
- Tests and dependencies (`#201`, `#202`): check recovered OpenCode usage against complete and interrupted calls, refresh the Rust dependencies and fuzz lockfile, and update the benchmark runner to `0.9.29`.
- CI and docs (`#200`, `#203`, `#204`, `#205`, `#208`, `#211`, `#212`): pin and verify CI tooling, limit automated reviews to ready pull requests, add `CONTRIBUTING.md` and the OpenSSF Best Practices badge, use the Scorecard badge mirror and lead the README Use section with `bigsister all --sample`.

# v0.7.0

BigSister v0.7.0 adds the `contested` concurrent-write detector, upgrades `rusqlite` to `0.44.0`, ports offline pricing drift checks to Rust and adds a fail-closed docs-only CI gate.

## New since v0.6.2

- Concurrent-write detector (`#196`): add `contested` (and include it in `all`) to flag files written by 2 or more distinct sessions during overlapping wall-clock intervals, with relative path resolution via session `cwd`, exact union overlap duration, `--paths` detail listing and `--fail-on contested=N` gating.

## Fixes and maintenance since v0.6.2

- Dependencies and CI (`#197`): upgrade `rusqlite` to `0.44.0`, add a fail-closed docs-only CI gate with Codecov `empty-upload`, enforce LF line endings via `.gitattributes` and add the `deps.rs` badge.
- Rust maintenance port (`#198`): replace the Python offline pricing drift checker with a Rust tool under `tools/check-prices-drift` and document porting decisions in `PORTING.md`.

# v0.6.2

BigSister v0.6.2 adds 1-hour cache TTL ROI summary metrics, fixes spaced JSON and non-first-key model parsing in Claude Code transcripts, adds a reproducible offline benchmark rerun kit, and enables tokenless Codecov uploads for public fork pull requests.

## New since v0.6.1

- Cache TTL ROI metrics (`#192`): report 1-hour cache TTL return-on-investment summaries alongside existing cache token breakdowns.
- Offline benchmark kit (`#188`, `#186`, `#193`): add a one-command offline rerun kit (`bench/run.sh`) and publish the 14–15 December 2026 re-check figures.

## Fixes and maintenance since v0.6.1

- Transcript parsing (`#182`, `#187`, `#191`): count assistant turns and replies in spaced JSON transcripts across model, cache and startup scanners, and price Claude replies when `model` is not the first message key.
- CI and quality gates (`#181`, `#184`, `#194`): add RAII temp-dir cleanup in tests, publish the verified mutation score workflow, and add a read-only tokenless `codecov-fork` job for public fork pull requests.

# v0.6.1

BigSister v0.6.1 cuts Claude Code JSONL scan latency and static musl RSS, publishes the 12 December 2026 offline transcript scan benchmark, updates the binary release workflow to `release-policy v0.12.1` for Windows ARM64 packaging, and carries forward all v0.6.0 features (whose release workflow failed on Windows ARM64 before publishing).

## New since v0.5.0

- Faster Claude Code JSONL scanning and lower musl RSS: zero-allocation RFC 8259 scanner, single-pass DFA prefilter, bounded 8-worker pipeline, inline `CompactId`, fast `-V`/`--version` path, lazy `PATH` scan and static musl allocator cleanup (28.9 ms / 10.8 MiB RSS on the 100-session offline benchmark).
- Saved baselines and CI delta gate: save pre-pruning snapshots and run `diff --fail-on-delta` to catch regressions across runs.
- Transcript adapters: support Cursor, GitHub Copilot CLI, Copilot VS Code and Copilot App SQLite stores with snapshot reconciliation.
- Antigravity and Codex coverage: add CLI/desktop labels, Protobuf/JSON metadata, hierarchy rollups for Antigravity, and session-cleanup-archive discovery plus normalized side-event handling for Codex.
- Pricing schedules: add effective-date pricing schedules with provenance tracking, verified Gemini 3/4 and Grok 4 rates, and an offline pricing drift checker alongside OTLP interop tests.

## Fixes and maintenance since v0.5.0

- Release packaging: pin `ryanduguid/release-policy` to `v0.12.1` (`c86cd15102fb`) and `taiki-e/install-action` to `v2.90.14` so Windows ARM64 release builds succeed without `unzip`.
- Security and dependency updates: update `serde_json` to `>=1.0.157` (RUSTSEC-2026-0649/0650), update `serde` from yanked `1.0.229` to `1.0.230`, update workspace Rust dependencies (`#179`) and disable unused `rusqlite` default features.

# v0.6.0

(Superseded before publication by v0.6.1 after Windows ARM64 `unzip` packaging failure in release run 48681252668.)

# v0.5.0

BigSister v0.5.0 fixes `--fail-on pipes` counting so a clean run with zero pipe problems passes `--fail-on pipes=0`.

## Fixes since v0.4.0

- `--fail-on pipes`: counts unique runs that had a problem (a known test, build or lint runner piped into a filter, an exit mask, or a failed Claude Code command showing an error neither rerun nor mentioned), so a run where those counts are all zero reports 0 problem runs rather than counting clean rows in the table. Table rows and `--json` fields stay unchanged.

# v0.4.0

BigSister v0.4.0 adds `--min-files`, so a CI gate fails on a scan with too little evidence, and widens 3 sections: `pipes` judges build and lint runs, other filters, exit masks and unmentioned failures; `polls` treats back-off checks as one command; `rereads` counts files read again with no change seen. `--fail-on pipes` and `--fail-on polls` can therefore fail runs that passed with v0.3.0.

## New since v0.3.0

- `--min-files N`: after the report prints, exit 4 when fewer than N transcript files hold a record in the window, and say on standard error how many did against how many it needs. It outranks `--fail-on`. Without it an empty scan exits 0, as before.
- `pipes` judges known build and lint runners (`cargo build`, `cargo check`, `cargo clippy`, `go vet`, `tsc` and `make`) as well as test runners, and counts runs piped into another filter (`grep`, `rg`, `sed`, `awk`, `cut`, `sort`, `uniq`, `tr`, `tee` or `wc`) as well as into `tail` or `head`.
- `pipes` counts exit masks, commands ending `|| true`, `|| :`, `; true`, `; :`, `|| exit 0` or `; exit 0` (after a clean-up or a search, whose failure is expected or reports a fact, they are not counted), and how many of them still showed a failure or an error line.
- `pipes` counts failed commands showing an error line that the session neither ran again exactly nor mentioned in a later reply. Only Claude Code sessions are judged for this: the other agents' logs keep no reply text that could clear a failure, so their failures are not judged. A command a hook denied, and exit 1 from `grep`, `rg`, `diff`, `cmp` or `test`, are not failures.
- `rereads` counts unchanged re-reads: a path and range read again since the session's last compaction with no write seen between. A change made by the user or a background process is not seen.
- New JSON fields: `pipes` adds `piped_into_another_filter`, `exit_masked`, `exit_masked_showed_an_error` and `failed_then_neither_rerun_nor_mentioned`; `rereads` adds `unchanged_rereads`.

## Changes since v0.3.0

- 3 section titles change. `pipes`: 'known test, build and lint runners piped into a filter, and exit masks (...); failures showing an error neither rerun nor mentioned (Claude Code)', was 'test runs piped into tail or head (...)'. `polls`: 'commands repeated within a session, exactly but for sleep and timeout durations', was 'commands repeated exactly within a session'. `rereads`: 'files read again after a context compaction, or with no change seen since the last read', was 'files read again after a context compaction'. A script that matches a title needs updating.
- `polls` compares commands with each `sleep` or `timeout` duration written as `N`, so `sleep 10; cat job.status` and `sleep 20; cat job.status` are one command, and a check whose waits grow now counts as polls.
- `--fail-on pipes` can find more rows: an agent whose only finding is a build or lint run piped into a filter, a run piped into a filter other than `tail` or `head`, an exit mask or an unmentioned failure now has a row. A session whose only finding is a build or lint run now counts, so a gate of `--fail-on pipes=0` can fail where it passed before. `--fail-on polls` can find more rows too, as back-off checks are now polls. Check a gate's counts against v0.4.0 before relying on it.

# v0.3.0

BigSister v0.3.0 adds a CI gate, Markdown and HTML reports, Cline's transcripts as a source, current prices fetched on request and cost by transcript folder.

## New since v0.2.1

- `--fail-on SECTION=COUNT`: after the report prints, exit 3 and name on standard error each section with more findings than COUNT, a section's findings being its table rows, those `--limit` leaves out included; repeatable. The README's 'In GitHub Actions' recipe runs it with `--markdown` and puts the report in the job summary.
- `--markdown`: the report as Markdown, a heading a section and a table for each table, with the figures the text report prints, to paste into a pull request or an issue.
- `--html`: the report as one self-contained HTML page with the tables `--markdown` prints, to save as a file: its styles are inline, it has no script, its content security policy lets it fetch nothing, every name and path is escaped, and it is light or dark to suit the system.
- Cline's transcripts (`~/.cline/data/sessions`, `~/.cline/data/tasks` and VS Code's `saoudrizwan.claude-dev/tasks`, or `--cline-root`) for `pipes`, `polls`, `tools` and `diff`; `--agent cline` reads them alone.
- `--prices-update`: fetches LiteLLM's price file over HTTPS with the system's `curl`, checks it all or nothing against the bundled prices and keeps only the prices it checked for later runs; a failed fetch falls back to the kept prices, else the bundled ones, with a warning. Without it, `bigsister` still makes no network call.
- `--by-folder`: a `models` table of input-side cost by transcript folder, so 2 Claude config folders signed in to 2 accounts show apart; `bigsister` reads no account name, email or id.
- `llms.txt`: what BigSister does and how to start, for assistants that read it.

## Changes since v0.2.1

- The bundled `gpt-5.6-sol` prices are OpenAI's standard prices from 1 December 2026, after its promotional rate ended on 30 November: US$5.00 per million input tokens, and US$10.00 for a prompt over 272,000 tokens.
- A price file is read in one pass, and a kept `--prices-update` file holds only the prices it checked, so later runs read a small file.
- Transcript sizes are counted without building a temporary string, so scans are faster.
- The README says that a folder option given on both sides of the subcommand reads only the later side.

## Fixes since v0.2.1

- `--prices-update` judges a fetch by the days usable once its file is written, so a fetch written just past midnight UTC is no longer refused; a key repeated inside a price entry is reported without a misleading line and column.

# v0.2.1

BigSister v0.2.1 adds a `permissions` section, a `diff` command, Antigravity's logs and OpenTelemetry trace files as sources, and new tables and measures in `cache`, `rereads`, `polls` and `models`. An install of v0.1.0 should also read v0.2.0's notes below.

## New since v0.2.0

- `cache`: sub-TTL (< 5 minute) cache-bust table classifying unexpected prefix rebuilds (model swap, tool load / schema change via `shapeHash`, mid-history edit / rewind, or proxy or prefix change) with avoidable USD penalty and token-share vs dollar-share divergence.
- `rereads`: compaction health metrics covering post/pre retention ratio (flagging > 95% drops), compaction thrashing (< 10% saved across 2+ consecutive passes) and post-compaction file-churn/revert detection (including pi `edit`/`write` `path` mapping and Codex `exec`-cell `apply_patch`, `writeFile` and `writeFileSync` edits).
- `polls`: truncation-triggered command re-run table flagging identical shell commands re-run within 2 turns of a truncated or stashed tool output.
- `diff <before> <after>`: side-by-side comparison of turns, tokens, cache hit %, cost, sub-TTL cache busts, compactions and waste across 2 session folders or `START..END` time windows.
- Antigravity's conversation logs (`~/.gemini/antigravity/brain`, `--antigravity-root`) for `pipes`, `polls` and `tools`; `--agent antigravity` reads them alone.
- `permissions`: the permission decisions Claude Code records on tool results (from about 2.1.299), allowed and blocked, by cause (your answer to a prompt, a hook, the safety check, auto mode, a rule or the permission mode), by tool and, for auto mode's blocks, by category; tool results with no decision recorded are counted, so older transcripts never read as nothing blocked. Rule text and reason codes are never printed.
- A scan that finds no record in the window prints `Nothing scanned` above the sections instead of zeros that read as a clean result; `--json` adds `records_scanned` and each root's `files_with_records`.
- `--by-day` adds a `models` table of input-side cost by the local day of each reply, latest first.
- OpenTelemetry GenAI spans in OTLP/JSON trace files (`--otlp-root`, `--agent otlp`), from any agent that records them, for `models` (cost by model, with cache reads and writes) and `tools` (calls and errors). A span counts as a reply only when its `gen_ai.operation.name` is absent or names an inference operation (`chat`, `generate_content`, `text_completion` or `realtime_inference`), so embeddings and agent spans are not counted as replies, and those with a model, token usage, a valid `endTimeUnixNano` and an end time inside the scan window are counted by operation in the `otlp_non_inference_spans` summary key and the `models` table of excluded operations; a span exported again counts once, and when an Anthropic export records the conversation and the response or tool call ID, a matching in-window Claude reply or completed Claude call is counted in its place.

## Fixes since v0.2.0

- `scan`: scope cross-file UUID deduplication to Claude Code and pi so Gemini CLI, Qwen Code and OpenCode per-session short IDs never collide across files or agents.

# v0.2.0

BigSister is ShaphansAudit renamed, with 4 new report sections, 4 more agents, priced estimates and CSV output.

## New since v0.1.0

- `context`: each request in Claude Code's request log, rebuilt, with its input's characters by part (system prompt, built-in tools, MCP tools by server, system messages, reminders, tool results, tool calls, thinking, text, other blocks), its recorded input tokens split across them, and the largest requests (Claude).
- `tools`: per tool, calls, the characters their results returned, errors, and image and document blocks; also runs of 3 or more errors in a row and calls repeated with the same input after erring twice (Claude, pi, OpenCode).
- `cache`: cache write tokens split into new context and context cached again after an idle gap, a model switch or otherwise, priced at the cache write price (Claude).
- `models`: input-side cost by model, reasoning effort and subagent type, and how many subagent sessions ran on their parent session's top-priced model (Claude).
- pi's sessions (`~/.pi/agent/sessions`, `--pi-root`) for `pipes`, `polls`, `rereads` and `tools`, and OpenCode's database (`~/.local/share/opencode`, `--opencode-root`) for `pipes`, `polls`, `rereads` and `tools`. OpenCode's database is read from a copy in memory, without a lock or a file beside it; `--agent pi` and `--agent opencode` read one of them alone.
- Gemini CLI's sessions (`~/.gemini/tmp`, `--gemini-root`) and Qwen Code's (`~/.qwen/projects`, `--qwen-root`) for `pipes`, `polls` and `tools`; `--agent gemini` and `--agent qwen` read one of them alone.
- `rereads` also counts files read again after a recorded Qwen Code compaction.
- `rereads` also splits compactions by the trigger Claude Code records (auto or manual), with the median and largest token count in context before them and the re-reads after them, so a manual compaction before a break can be compared with an automatic one.
- Each `tokens est` column is followed by a `usd est` column: the estimate at the bundled price of the model that read it (every active Claude model, OpenAI's GPT-6, GPT-6.2, GPT-5.6 and Codex models, priced by prompt size where the price depends on it). `--usd-per-mtok USD` prices every estimate at one rate instead, and `--prices FILE` reads prices from a file with LiteLLM's field names.
- `--csv` prints the report's sections as one CSV table, a value a record.
- `--by-branch` adds a `models` table of input-side cost by the Git branch Claude Code records on each reply.
- Each section with a dollar column names its price basis in its summary (`usd_basis`: `bundled`, `usd_per_mtok` or `prices_file`).
- `all` starts with `ranked`: polls' output, re-reads after compactions, unused tool schemas and unused skills, each as estimated tokens and dollars over the whole window, most dollars first.
- `--sample` runs any section on sample transcripts built into `bigsister`, so a first run gives a full report before there are transcripts to read; with no transcript folder, the error suggests it.
- `schemas` also counts skills listed against skills used, and `polls` the characters every non-blank command's results returned, by verb class.
- The run header gives the reason each unreadable file or folder was unreadable.
- `--json` prints `schema_version` 2, which adds the dollar and unpriced columns, each root's `unreadable_reasons` and the new sections.

## Fixes since v0.1.0

- A Claude record copied into another transcript, as when a session is resumed, counts once, as does a reply another transcript holds under new uuids.
- Codex commands are paired with the result records Codex writes as each ends; a command or read path that a cell builds from values is skipped rather than guessed.
- A tool id that JSON escapes in its result's line is found.

## Renamed from ShaphansAudit

BigSister was called ShaphansAudit until 19 November 2026, and its repository moved from `yungSNAT/ShaphansAudit` to `yungSNAT/BigSister`; GitHub redirects the old address. This release renames the executable, so a v0.1.0 install needs these changes:

- The executable is `bigsister` (`bigsister.exe` on Windows), not `shaphan`. Scripts that run `shaphan` run `bigsister` instead.
- Release archives are named `bigsister-0.2.0-<target>` and hold `bigsister`, where v0.1.0's were `shaphansaudit-0.1.0-<target>` holding `shaphan`. Install it where `shaphan` was, then delete `shaphan`.
- From source, the Cargo package is `bigsister`: `cargo install --locked --git https://github.com/yungSNAT/BigSister bigsister`, then `cargo uninstall shaphansaudit`.
- The `--json` output's `tool` field is `bigsister`, and the text report's first line starts with `bigsister`.
- To check a release's provenance, pass `--repo yungSNAT/BigSister` to `gh attestation verify`; v0.1.0's provenance still names `yungSNAT/ShaphansAudit`.
- A clone keeps working through the redirect; `git remote set-url origin https://github.com/yungSNAT/BigSister.git` points it at the new address.

BigSister keeps no configuration, cache or state file and reads no environment variable of its own, so nothing saved under the old name needs renaming.

## Licence

From this release BigSister is under Apache-2.0. v0.1.0 stays under FSL-1.1-ALv2, and becomes available under Apache-2.0 2 years after its release.
