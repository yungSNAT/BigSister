<p align="center">
  <picture>
    <source media="(max-width: 600px) and (prefers-color-scheme: light)" srcset=".github/assets/banner-phone-light.svg">
    <source media="(max-width: 600px)" srcset=".github/assets/banner-phone.svg">
    <source media="(prefers-color-scheme: light)" srcset=".github/assets/banner-light.svg">
    <img src=".github/assets/banner.svg" width="100%" alt="BigSister. Find where your coding agent's tokens go, from its own transcripts. Pixel art of stacked coins beside the BigSister wordmark in slab-serif block letters.">
  </picture>
</p>

<div align="center">

[![CI](https://github.com/yungSNAT/BigSister/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/yungSNAT/BigSister/actions/workflows/ci.yml?query=branch%3Amain)
[![Codecov](https://codecov.io/gh/yungSNAT/BigSister/branch/main/graph/badge.svg)](https://app.codecov.io/gh/yungSNAT/BigSister/tree/main)
[![Mutation score (CLI options)](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FyungSNAT%2FBigSister%2Fmain%2F.github%2Fmutation-score%2Fbadge.json)](.github/mutation-score/report.md)<br>
[![SonarCloud](https://sonarcloud.io/api/project_badges/measure?project=yungSNAT_ShaphansAudit&metric=alert_status)](https://sonarcloud.io/summary/new_code?id=yungSNAT_ShaphansAudit)
[![Codacy code quality](https://app.codacy.com/project/badge/Grade/0f24d7a2329f44358af9054ddf93fc4d)](https://app.codacy.com/gh/yungSNAT/BigSister/dashboard)
[![CodeQL](https://github.com/yungSNAT/BigSister/actions/workflows/codeql.yml/badge.svg?branch=main)](https://github.com/yungSNAT/BigSister/actions/workflows/codeql.yml?query=branch%3Amain)
[![dependency status](https://deps.rs/repo/github/yungSNAT/BigSister/status.svg)](https://deps.rs/repo/github/yungSNAT/BigSister)<br>
[![SLSA build provenance](.github/assets/badges/slsa.svg)](https://github.com/yungSNAT/BigSister/attestations)
[![OpenSSF Scorecard](https://raw.githubusercontent.com/ryanduguid/.github/badges/yungSNAT/BigSister.svg)](https://scorecard.dev/viewer/?uri=github.com/yungSNAT/BigSister)
[![OpenSSF Best Practices](https://www.bestpractices.dev/projects/18336/badge)](https://www.bestpractices.dev/projects/18336)
[![OSV-Scanner](https://github.com/yungSNAT/BigSister/actions/workflows/osv-scanner.yml/badge.svg?branch=main)](https://github.com/yungSNAT/BigSister/actions/workflows/osv-scanner.yml?query=branch%3Amain)
[![VirusTotal](.github/assets/badges/virustotal.svg)](https://github.com/yungSNAT/BigSister/releases/latest)<br>
[![Latest release](https://img.shields.io/github/v/release/yungSNAT/BigSister?style=flat&label=release&labelColor=000000&color=66023C)](https://github.com/yungSNAT/BigSister/releases/latest)
[![licence: Apache-2.0](.github/assets/badges/licence.svg)](#licence)
[![Listed on Rustyard](https://rustyard.store/badge.svg)](https://rustyard.store/apps/bigsister/)

[When it fits](#when-bigsister-fits) · [Install](#install) · [Use](#use) · [Privacy](#privacy) · [Limits](#limits) · [FAQ](#frequently-asked-questions) · [Development](#development) · [Credits](#credits) · [Licence](#licence)

</div>

BigSister is a free command-line tool that finds wasted tokens and repeated work in Claude Code, Codex and other coding agent transcripts. It is for developers who want to know where an agent's usage went. Run `bigsister all` to see which commands ran again, which files the agent reread, which test failures a pipe hid and where it spent tokens.

- It reads the sessions that Claude Code, Codex, Antigravity (desktop and CLI), [Hermes Agent](https://github.com/NousResearch/hermes-agent), [Reformed Agent](https://github.com/yungSNAT/reformed-agent), [OpenClaw](https://github.com/openclaw/openclaw), [pi](https://github.com/earendil-works/pi), [OpenCode](https://github.com/anomalyco/opencode), [Gemini CLI](https://github.com/google-gemini/gemini-cli), [Qwen Code](https://github.com/QwenLM/qwen-code), [Cline](https://github.com/cline/cline), Cursor and GitHub Copilot already save on your machine.
- It runs locally and prints names, paths, counts, sizes and times, as listed under [Privacy](#privacy). It never prints message text, tool inputs or tool outputs, and it makes no network call unless you pass `--prices-update`.
- It is one executable for Linux, macOS or Windows, with checksums and signed build provenance, under Apache-2.0.
- In a [benchmark](#benchmark) on 17 December 2026, v0.7.0 scanned 100 synthetic Claude Code sessions in 37 ms.

The [report guide](#use) lists which sources support each measure, from context loaded before the first reply to slow hooks. For any other agent that records OpenTelemetry GenAI spans, it reads the OTLP/JSON trace files in a folder you name (`--otlp-root`) for cost by model and tool errors. Quit Hermes Agent, Reformed Agent or OpenClaw before you scan its sessions, and read [how their totals are counted](#hermes-agent-reformed-agent-and-openclaw-totals).

## When BigSister fits

BigSister fits when you want to find waste in past sessions, compare 2 periods or fail a CI job on what it finds, without telemetry, an account or a model call. Choose something else when:

- you need full usage and cost totals, which a dedicated usage counter gives. BigSister's dollar figures are estimates, not a bill
- a check built into your agent is enough, such as Claude Code's `/usage` or Codex's `/status`. BigSister needs an install
- you want cost by model for Codex, pi, OpenCode, Gemini CLI, Qwen Code, Antigravity or Cline transcripts, which the `models` section does not cover.

[Limits](#limits) compares the measures in more detail.

## Install

[BigSister v0.14.0](https://github.com/yungSNAT/BigSister/releases/tag/v0.14.0) ships 6 prebuilt executables for Linux (`x86_64` and `aarch64`, statically linked with musl), macOS (`x86_64` and `aarch64`) and Windows (`x86_64` and `aarch64`), with a `SHA256SUMS` file, SPDX SBOMs and signed build provenance.

With the [GitHub CLI](https://cli.github.com/) installed, the installer from [release-policy](https://github.com/ryanduguid/release-policy), which builds the releases, checks who built a release as well as its checksum: it installs nothing unless `gh` verifies `SHA256SUMS` and the archive against the release's signed provenance and the archive matches its `SHA256SUMS` line. It installs into `${XDG_DATA_HOME:-$HOME/.local/share}/bigsister` on Linux and macOS or `%LOCALAPPDATA%\Programs\bigsister` on Windows; `--modify-path` (`-ModifyPath` on Windows) also adds that folder to your `PATH`. On Linux and macOS:

```bash
curl -fsSL https://raw.githubusercontent.com/ryanduguid/release-policy/ffbeffd5ff595b9b2fcaa885395ffb21108aaa2b/scripts/install.sh |
  sh -s -- --modify-path yungSNAT/BigSister v0.14.0
```

On Windows, in PowerShell:

```powershell
$url = 'https://raw.githubusercontent.com/ryanduguid/release-policy/ffbeffd5ff595b9b2fcaa885395ffb21108aaa2b/scripts/install.ps1'
& ([scriptblock]::Create((Invoke-RestMethod $url))) yungSNAT/BigSister v0.14.0 -ModifyPath
```

On macOS and Linux, you can also install from the [Homebrew tap](https://github.com/yungSNAT/homebrew-tap) (`bigsister` v0.14.0):

```bash
brew install yungSNAT/tap/bigsister
```

Without the GitHub CLI, check the checksum yourself. The commands below download v0.14.0 for Linux x86_64, stop if the checksum differs and install to `~/.local/bin`. Include that directory in your `PATH`. For other targets, replace `x86_64-unknown-linux-musl` with `aarch64-unknown-linux-musl`, `x86_64-apple-darwin` or `aarch64-apple-darwin`. On macOS use `shasum -a 256 --check`.

```bash
base=https://github.com/yungSNAT/BigSister/releases/download/v0.14.0
asset=bigsister-0.14.0-x86_64-unknown-linux-musl.tar.gz
curl -fsSLO "$base/$asset" && curl -fsSLO "$base/SHA256SUMS" &&
  awk -v f="$asset" '$2 == f' SHA256SUMS | sha256sum --check &&
  mkdir -p ~/.local/bin && tar -xzf "$asset" -C ~/.local/bin bigsister &&
  ~/.local/bin/bigsister --version
```

On Windows, in PowerShell (swap `x86_64-pc-windows-msvc` for `aarch64-pc-windows-msvc` on arm64):

```powershell
$base = 'https://github.com/yungSNAT/BigSister/releases/download/v0.14.0'
$asset = 'bigsister-0.14.0-x86_64-pc-windows-msvc.zip'
Invoke-WebRequest "$base/$asset" -OutFile $asset
Invoke-WebRequest "$base/SHA256SUMS" -OutFile SHA256SUMS
$sum = (Select-String -Path SHA256SUMS -SimpleMatch $asset).Line.Split(' ')[0]
if ((Get-FileHash $asset -Algorithm SHA256).Hash -ne $sum) { throw 'checksum mismatch' }
Expand-Archive $asset "$env:LOCALAPPDATA\Programs\bigsister" -Force
& "$env:LOCALAPPDATA\Programs\bigsister\bigsister.exe" --version
```

A matching checksum verifies the download's integrity. To check who built it, run `gh attestation verify <file> --repo yungSNAT/BigSister --signer-workflow ryanduguid/release-policy/.github/workflows/release-binary.yml --source-ref refs/tags/v0.14.0` with the [GitHub CLI](https://cli.github.com/) (for v0.1.0, use `--repo yungSNAT/ShaphansAudit --source-ref refs/tags/v0.1.0`); [Verify a release](https://github.com/ryanduguid/release-policy/blob/main/docs/verify-a-release.md) explains what it proves.

### From source

With Rust 1.99 or later installed, this builds and installs `bigsister`:

```bash
cargo install --locked --git https://github.com/yungSNAT/BigSister bigsister
```

To build from a clone instead, with the compiler pinned in `rust-toolchain.toml` (rustup installs it if needed):

```bash
git clone https://github.com/yungSNAT/BigSister
cd BigSister
cargo install --locked --path .
```

## Use

Start with the synthetic sample built into `bigsister` (it reads none of your folders and writes no file):

```bash
bigsister all --sample
```

In v0.14.0, the opening `ranked` section leads with `polls` (`output of commands run again with no edit since`) at 1,010 estimated waste tokens (10 of them unpriced; an illustrative US$0.01 at bundled prices), followed by `rereads` after a compaction and unused tool `schemas`. The sample holds synthetic Claude Code, Codex and pi sessions, with a Claude Code request log, and every section finds something in it. `--json`, `--csv`, `--markdown`, `--html`, `--limit`, `--agent` and the price options work with it; `--since` and the folder options do not, as the sample has its own window, from 2026-11-01. Hook and verb labels still name only programs found on your machine.

To scan your local transcripts, run:

```bash
bigsister all
```

By default, `bigsister all` scans the last 7 days of local transcripts. The [options table](#options) lists the folders for each source. To run one detector over a shorter period, try `bigsister hooks --since 24h`.

If BigSister finds no transcript folders, it exits with code 1 and suggests the sample above. If the folders exist but contain no records in the time window, BigSister prints `Nothing scanned` and exits with code 0. In that case the zeros mean there was no data to check. In JSON, look for `records_scanned: false` and each root's `files_with_records` count.

From a clone, this runs it on the synthetic test transcripts:

```bash
bigsister all --since 2026-11-01 --claude-root tests/fixtures/claude --codex-root tests/fixtures/codex
```

This excerpt from a v0.6.0 build omits the `startup`, `context`, `schemas`, `polls` and `rereads` sections. The machine had no `rtk`. Hook labels depend on which programs BigSister finds.

```text
bigsister 0.6.0: records since 2026-11-01 00:00 +11:00
claude: 3 files under tests/fixtures/claude (unreadable files or folders: 0, lines skipped: 1, compressed files skipped: 0)
codex: 2 files under tests/fixtures/codex (unreadable files or folders: 0, lines skipped: 0, compressed files skipped: 0)

== pipes: known test, build and lint runners piped into a filter, and exit masks (Claude, OpenCode and Cline Bash, Codex commands, pi bash and powershell, Gemini and Qwen shell); failures showing an error neither rerun nor mentioned (Claude Code and Codex) ==
test runs: 5
piped into tail or head: 5
over ssh not judged: 1
guarded with pipefail or pipestatus: 1
unguarded: 3
unguarded results found: 2
unguarded reported success: 2
showed a failure but reported success: 1
showed no pass or fail line: 0
piped into another filter: 0
exit masked: 0
exit masked showed an error: 0
failed then neither rerun nor mentioned: 0
codex outputs not paired: 0

By agent
  agent   test runs  piped into tail or head  over ssh not judged  guarded with pipefail or pipestatus  unguarded  unguarded results found  unguarded reported success  showed a failure but reported success  showed no pass or fail line  piped into another filter  exit masked  exit masked showed an error  failed then neither rerun nor mentioned
  claude          5                        5                    1                                    1          3                        2                           2                                      1                            0                          0            0                            0                                        0

== hooks: hook runs, cancellations and durations (Claude) ==

By hook name and command, most cancellations first
  hook name             hook           runs  cancelled  timed out  errors  median ms  p90 ms  max ms  median output chars
  PreToolUse:Bash       (other)           1          1          1       0      15000   15000   15000                    -
  SessionStart:startup  hub-digest.js     1          0          0       0        120     120     120                   19
  PreToolUse:Bash       guard.exe         1          0          0       0         40      40      40                    0
```

`context` needs the request log that recent Claude Code versions write into their transcripts; the main fixtures have none, so this shows it on the sample's:

```bash
bigsister context --sample
```

| Command | Agents | Reports |
|---|---|---|
| `ranked` | (from the sections below) | With `all` only, printed first: the largest estimated costs of 4 figures that share one basis (characters a model read divided by 4, at its input price): polls' output, re-reads after compactions, tool schemas loaded but never called and skills listed but never used, each summed over all its rows and ranked by dollars. They can overlap, so they are not added up; cache rebuilds and model choice are priced on other bases and left out |
| `startup` | Claude | Characters loaded before the first non-synthetic reply of each main session, by source: instruction files, hook output, listings, tool schemas and MCP instructions; also the input tokens recorded for that first reply |
| `context` | Claude | Each request Claude Code's request log records, rebuilt: its input's characters by part (system prompt, built-in tools, MCP tools, system messages, reminders, tool results, tool calls, thinking, text, other blocks) and by MCP server, its recorded input tokens split across the parts by their share, and the largest requests; a request naming a message its transcript does not hold counts as partly rebuilt, in no table |
| `schemas` | Claude | Per tool or MCP server: sessions that loaded its schema, sessions that called it, and the characters loaded in sessions that never called it; the same for each skill listed against the skills used |
| `pipes` | Claude, Codex, pi, OpenCode, Gemini, Qwen, Antigravity (desktop and CLI), Cline | Known test, build and lint runners (see [DESIGN](docs/DESIGN.md)) piped into `tail`, `head` or another filter such as `grep` without `pipefail` keeping the failure in the exit status (together with `-e`/`errexit` or as the command's exit in the same shell; a subshell's or function body's setting ends with it and one after `&&` lasts only through that `&&` chain), or the runner's `PIPESTATUS` handed on by the command after the pipeline (by `exit`, `return` as the last command or a `[`/`[[`/`test`/`(( ... ))` check followed by `exit`, `&& ... \|\| exit` or `then`/`else exit`, directly or through a variable saved from it; printing it does not count), and how many printed a failure whilst the call reported success; exit masks such as `\|\| true` or `\|\| echo`, including those in `ssh` and shell `-c` commands, and runner failures a later command can hide after `set +e` and how many still printed an error; and, for Claude Code and Codex, failures left unmentioned and API errors followed by a success claim, in total and by agent |
| `polls` | Claude, Codex, pi, OpenCode, Gemini, Qwen, Antigravity (desktop and CLI), Cline | Commands repeated within a session, exactly but for `sleep` and `timeout` durations, split into polls (no file edit since the last run) and reruns after an edit, the polls of a command whose previous run's result was an error, the characters polls returned, each verb class's total command result characters and identical commands re-run within 2 turns of a truncated or stashed output |
| `rereads` | Claude, Codex, pi, OpenCode, Qwen | Files read again after a context compaction that had been read before it, and the characters those re-reads returned; files read again with no change seen (the same path and range, with no edit, writing shell command or other tool call that may write between; changes by the user or a background process are not seen); also compactions by recorded trigger (auto or manual) and compaction health: post/pre retention ratio (flagging > 95% drops), thrashing (< 10% saved across 2+ consecutive passes) and post-compaction file-churn/revert loops |
| `tools` | Claude, pi, OpenCode, Gemini, Qwen, Antigravity (desktop and CLI), Cline, Cursor, GitHub Copilot, OpenClaw, OTLP | Per tool: calls, the characters their results returned, errors, and image and document blocks; also runs of 3 or more errors in a row (cascades) and calls repeated with the same input after erring twice (retry churn) |
| `cache` | Claude | Cache write tokens split into new context and context cached again (rebuilt) after an idle gap, a model switch or otherwise, plus sub-TTL (< 5 minute) cache busts with raw token share vs cache-weighted USD share divergence, full rebuild reason attribution (API/input changes, 5m vs > 60m TTL expiry and explicit unknowns) and median prior cache-read baseline drop tracking |
| `models` | Claude, Cursor, GitHub Copilot, Hermes Agent, Reformed Agent, OpenClaw, OTLP | Input and output costs by scope, model, reasoning effort and subagent type, and how many subagent sessions ran on their parent session's top-priced model |
| `hooks` | Claude | Hook runs, cancellations, timeouts and durations, by event, matcher and hook |
| `permissions` | Claude | The permission decisions Claude Code 2.1.299 and later records on tool results: allowed and blocked, each by one cause (you, answering a prompt; a hook; the safety check; auto mode; a permission rule; the permission mode), by the recorded fields, by tool, and auto mode's blocks by category; tool results with no decision recorded are counted apart |
| `contested` | Claude, Codex, pi, OpenCode, Gemini, Qwen, Antigravity (desktop and CLI), Cline, Cursor, GitHub Copilot, OpenClaw | Files written by 2 or more distinct sessions during overlapping wall-clock `[first_write, last_write]` intervals, grouped by participating agents (with `--paths`, lists each contested path, participating sessions, writes and merged overlap seconds); sequential handoffs never trigger |
| `baseline` | Same as `diff` | `bigsister baseline save before.json` saves totals and estimates for the selected time window without transcript text. Add `--label NAME` to name the snapshot. You can still compare it after pruning the transcripts. |
| `diff` | As listed for `models`, `cache`, `rereads`, `polls` and `schemas` | `bigsister diff <before> <after>` compares turns, tokens, cache hits, costs, compactions and waste. Each side can be a session folder, a `START..END` time window or a saved baseline file, as in `bigsister diff before.json after.json`. Use the same agent scope and pricing on both sides. See [worked synthetic usage diffs](docs/usage-diff-example.md) and [Antigravity totals](#where-are-the-antigravity-token-totals) |
| `live` | Claude, Codex, Antigravity (desktop and CLI) | Recent and active session status (`live`, `cut off`, `idle`, `unknown`) from transcript tails without reading message text or conversation titles: Claude turn state, rate-limit stops and Windows `~/.claude/sessions/<pid>.json` process liveness (`--claude-sessions-root`); Codex turn state and latest turn-local `rate_limits.primary`; Antigravity transcript and WAL recency with active-child propagation. Pass `--session ID` to inspect one session across its full history and `--paths` to include each session's working folder |
| `stranded` | Claude, Codex | Read-only check (`bigsister stranded --root DIR`) of Git work trees (including linked worktrees) that are dirty, have unpushed commits or have unknown push status (no remote-tracking refs or failed push check), whose newest change falls within `--days` (default 3) and have no live session working in them. Counts by attendance status print by default; pass `--paths` for unattended work-tree paths and `--by-branch` for sanitised Git branch names |
| `handoff` | Same as `all` | Exports an allowlisted PII-free redacted session handoff summary as Markdown (counts, percentages and totals only; omits root folders, file paths, session ids, Git branches, tool, MCP, skill and hook names, model ids and transcript text). Refuses `--paths`, `--by-branch` and `--by-folder`; supports `--json`, `--csv`, `--html`, `--fail-on` and `--min-files` |
| `statusline` | Same as `models` | Prints one privacy-safe status line (or one compact JSON object with `--json`) with window input-side USD estimate, total tokens, cache read percentage and the active rolling 5-hour UTC billing block's remaining time, burn rate and projection; works with `--sample`, `--since`, `--agent`, `--prices`, `--usd-per-mtok` and `--on-write` |

### How do I check Antigravity tool errors?

Run `bigsister tools --agent antigravity` to see desktop and CLI results separately. Choose `--agent antigravity-desktop` or `--agent antigravity-cli` to read just one source. Add `--json` for counts by source and tool.

BigSister pairs calls with results in transcript order when their counts match. It reports calls, errors and result sizes. It does not report tool durations or count `CHECKPOINT` events as context compactions.

### Where are the Antigravity token totals?

In JSON, read `roots[].hierarchy.unique_total_tokens` for each source. BigSister counts each recorded usage event once, even when a parent session includes a subagent's usage.

In `diff`, Antigravity contributes to the poll estimates. The table's turn, input, output, cache and input cost figures come from Claude Code. BigSister does not price Antigravity usage in that table. With only Antigravity transcripts, those rows and the compaction count can show zero even when the source totals are positive. A dash in the percentage column (`null` in JSON) means the change could not be calculated.

### Options

| Option | Default | Meaning |
|---|---|---|
| `--since` | `7d` | Start of the window: `Nd`, `Nh`, a date (local midnight) or an RFC 3339 time |
| `--sample` | off | Read the sample transcripts built into `bigsister` instead of your folders, from 2026-11-01; not with `--since` or a folder option |
| `--agent` | `all` | `claude`, `codex`, `pi`, `opencode`, `gemini`, `qwen`, `antigravity`, `antigravity-desktop`, `antigravity-cli`, `cline`, `cursor`, `copilot-cli`, `copilot-vscode`, `copilot-app`, `hermes`, `openclaw`, `otlp` or `all` |
| `--claude-root DIR` | `~/.claude/projects` | Claude Code transcript folder; give it once for each folder to read, such as each account's config folder |
| `--codex-root DIR` | `~/.codex/sessions` and `~/.codex/archived_sessions` | Codex transcript folder; a given folder replaces both |
| `--pi-root DIR` | `~/.pi/agent/sessions` | pi session folder |
| `--opencode-root DIR` | `~/.local/share/opencode` | OpenCode data folder, holding `opencode.db` |
| `--gemini-root DIR` | `~/.gemini/tmp` | Gemini CLI session folder |
| `--qwen-root DIR` | `~/.qwen/projects` | Qwen Code session folder |
| `--antigravity-root DIR` | `~/.gemini/antigravity/brain` | Antigravity desktop conversations |
| `--antigravity-cli-root DIR` | `~/.gemini/antigravity-cli/brain` | Antigravity CLI conversations |
| `--cursor-root DIR` | `~/.cursor/projects` | Cursor project transcripts |
| `--copilot-cli-root DIR` | `~/.copilot/session-state` | GitHub Copilot CLI sessions |
| `--copilot-vscode-root DIR` | `~/.config/Code/User/workspaceStorage` | GitHub Copilot sessions in VS Code |
| `--copilot-app-root DIR` | `~/.copilot/app` | GitHub Copilot App sessions |
| `--hermes-root DIR` | `~/.hermes` (`~/AppData/Local/hermes` on Windows), `~/.reformed-agent` and its earlier `~/.hermes-agent-ultra` | `--agent hermes` reads Hermes Agent's `state.db` and Reformed Agent's `sessions.db`, in the home and in each `profiles/*`. Giving a folder replaces all 3 defaults. Repeat for each home you want to scan, including any custom `HERMES_HOME`; a Hermes Agent session copied between homes counts in the first one read |
| `--openclaw-root DIR` | `~/.openclaw` | OpenClaw state folder, holding `agents/*/agent/openclaw-agent.sqlite`; `--agent openclaw` |
| `--cline-root DIR` | `~/.cline/data/sessions`, `~/.cline/data/tasks` and VS Code `saoudrizwan.claude-dev/tasks` | Cline transcript folder; a given folder replaces the defaults |
| `--otlp-root DIR` | none | Folder of OTLP/JSON trace files holding GenAI spans (`*.json`, `*.jsonl`, `*.jsonl.zst`), as a collector's file exporter writes them; read only when given |
| `--json` | off | Print one JSON object with `schema_version` 2 |
| `--csv` | off | Print the report's sections as one CSV table, one value a record; not with `--json` |
| `--markdown` | off | Print the report as Markdown, a heading a section and a table for each table, with the figures the text report prints, to paste into a pull request or an issue; not with `--json` or `--csv` |
| `--html` | off | Print the report as one self-contained HTML page with the tables `--markdown` prints, to save as a file and open in a browser: its styles are inline, it has no script and its content security policy lets it fetch nothing; the `ranked` section also gets an inline SVG bar chart of estimated waste in US dollars; every name and path is escaped; light or dark to suit the system; not with `--json`, `--csv` or `--markdown` |
| `--share` | off | Emit an allowlisted PII-free summary (counts, percentages, totals and fixed built-in categories only) across text, `--markdown`, `--json`, `--csv` or `--html`: replaces root folders with `(redacted)` and drops skipped-root paths, unreadable reasons, notes, paths, session ids, branches, tool, MCP, skill and hook names, command verbs and model ids; not with `--paths`, `--by-branch` or `--by-folder` |
| `--limit N` | 20 | Rows per table |
| `--paths` | off | List re-read and contested file paths, `live` session working folders and `stranded` unattended work-tree paths |
| `--by-branch` | off | Add a `models` table of input and output costs by the Git branch each reply records, and a `branch` column to `stranded --paths`; off by default, as branch names can be private |
| `--by-day` | off | Add a `models` table of input and output costs by the local day of each reply, latest first, so `--limit` keeps the latest days |
| `--by-block` | off | Add a `models` table of input and output costs by rolling 5-hour UTC billing window starting at the UTC hour floor of the first reply after the previous window ended, latest first, so `--limit` keeps the latest blocks |
| `--by-folder` | off | Add a `models` table of input and output costs by transcript folder, so 2 Claude config folders signed in to 2 accounts show apart; each reply counts under the one folder where `models` counts it (an OTLP export of a Claude reply under the Claude folder), so the rows add up to the `models` table; `bigsister` reads no account name, email or id |
| `--usd-per-mtok USD` | off | Price every token estimate, and `cache`'s write tokens at its write multipliers, at this one rate in US dollars per million tokens, instead of each model's price (above 0, up to 1000) |
| `--prices FILE` | the bundled prices | Price token estimates from this price file instead; not with `--usd-per-mtok` |
| `--prices-update` | off | Fetch current prices, check them and keep them for later runs (below); not with `--prices` or `--usd-per-mtok` |
| `--on-write` | off | Print the report, then print it again each time a file it reads is written, added, truncated or removed, until Ctrl-C stops it (below) |
| `--on-write-interval SECONDS` | 2 | Seconds between `--on-write`'s checks for writes, from 1 to 3600 |

Each folder option can be given more than once, on one side of the subcommand: given on both, as in `bigsister --claude-root a models --claude-root b`, only the folders after the subcommand are read. Two folders of one agent where one is the other or inside it are refused, as their transcripts would count twice.

To let a coding agent answer plain-language questions such as 'where did my usage go' or 'is my cache expiring' from this report, give it the skill in [`skills/bigsister/SKILL.md`](skills/bigsister/SKILL.md).

Columns ending in `tokens est` (`_tokens_est` in JSON) estimate tokens as the characters beside them divided by 4, rounded up in each row, so rows need not add up to a total. Each is followed by `usd est` (`_usd_est`), priced once at the reading model's uncached input price (bundled from published prices checked on 22 December 2026 and updated for Gemini 4 Argon on 28 December, with no network call unless you pass `--prices-update`), and `unpriced tokens est` for any part without a price; `--usd-per-mtok` prices every estimate at one rate instead. Dollars are an illustration, not a bill: cached re-sends cost less, text kept in context costs again in later turns, `startup` and `context` stay unpriced (`context`'s `est input tokens` split recorded input tokens by character share), and `cache` prices recorded input and cache tokens. `models` also reports output costs separately. Check `unpriced_output_tokens` before comparing estimates. The output rate follows the prompt size, including cached tokens. `--usd-per-mtok` overrides input prices only. Each priced section reports its `usd_basis` (`bundled`, `usd_per_mtok`, `prices_file` or `prices_update`) and names the prices and date in its note. [docs/DESIGN.md](docs/DESIGN.md#measures) defines prompt-size tiers, reader matching and cache multipliers.

`--prices FILE` replaces the bundled prices with a price file, so prices can be kept current without a new release; `bigsister` still makes no network call. A price file is a JSON object keyed by the model id a transcript records, such as `claude-opus-5-5` or `gpt-6.1-sol`. Each entry's `input_cost_per_token` is the price of one uncached input token in US dollars, and an optional `input_cost_per_token_above_<N>k_tokens` is the price when the reading reply's prompt is over N thousand tokens. `models` uses `output_cost_per_token` and `output_cost_per_token_above_<N>k_tokens` for output. If the output rate is absent or the model has a dated input schedule, BigSister counts those output tokens as unpriced. These are the field names of LiteLLM's [`model_prices_and_context_window.json`](https://github.com/BerriAI/litellm/blob/main/model_prices_and_context_window.json), so you can download that file yourself and pass it, or start from the bundled prices in [`src/prices.json`](src/prices.json):

```json
{
  "claude-opus-5-6": {"input_cost_per_token": 4e-06, "output_cost_per_token": 2e-05},
  "claude-haiku-5-5": {"input_cost_per_token": 1e-07, "input_cost_per_token_above_100k_tokens": 5e-07}
}
```

The bundled [Grok rates](https://docs.grok.com/developers/pricing) for 4.3, 4.5, 4.6 and 4.7 switch at **200,000** prompt tokens. A supplied `above_200k_tokens` field switches at **200,001**.

The [Gemini 4 Argon rates](https://cloud.google.com/model-garden/pricing) cover uncached input and text output. From 13 October to 30 November 2026, the global rates were US$2 and US$10 per million tokens respectively. From 1 December they were US$4 and US$20. BigSister leaves usage without a reliable timestamp unpriced for this model.

A model missing from the file is unpriced, as is one priced by prompt size whose prompt size is not recorded (such as a Codex result no recorded call of its turn reads). A file that cannot be read, is not a JSON object, repeats a key within an object, has an entry that is not an object, a price that is not a number of at least 0 (or is above 0 but below about 2.2e-308, too small to tell from 0), a tier field written another way or no priced model at all stops the run with exit code 1 and names the file and the entry.

`--prices-update` fetches the same file via your system's `curl`, validates it and caches the price fields in your cache folder (`%LOCALAPPDATA%\bigsister` on Windows, `~/Library/Caches/bigsister` on macOS, `$XDG_CACHE_HOME/bigsister` or `~/.cache/bigsister` elsewhere). A bundled model the file lacks keeps its bundled price. Later runs use the cached prices whilst valid; `--prices FILE` and `--usd-per-mtok` take precedence. If the fetch or validation fails, nothing is overwritten, a one-line warning prints to standard error, the exit code is unchanged and the run falls back to any earlier cached file, else the bundled prices. See [Privacy](#privacy) for the `curl` invocation and [docs/DESIGN.md](docs/DESIGN.md#measures) for the size, range and date checks.

`--csv` prints a header, `section,kind,table,row,column,value`, then a record for each value `--json` prints under `detectors`: a section's title (`section_title`), summary pairs (`summary`, with the key as `column`) and notes (`note`), and each table's title (`table_title`), `omitted` count and cells (`cell`, with the column name). Tables and rows are numbered from 0. Each `value` is written as JSON, so text keeps its double quotes and a spreadsheet never reads it as a formula, and a JSON parser gives back the `--json` value. Fields follow RFC 4180, with CRLF line ends. The run header (version, window and folders) is left out.

`--fail-on SECTION=COUNT` gates a CI job: after the report prints, `bigsister` exits 3 and names each section whose findings exceed its count on standard error. Repeat it for several sections, for example `bigsister all --since 24h --fail-on pipes=0 --fail-on hooks=5`. A section's findings are the rows of its tables, counting rows `--limit` leaves out, except `pipes`, which counts distinct problem runs (`unguarded`, `exit_masked` and `failed_then_neither_rerun_nor_mentioned`, counted once per run even when categories overlap), so clean or `pipefail`-guarded runs without another problem pass `--fail-on pipes=0`, and `stranded`, which counts unattended dirty, unpushed or push-status-unknown work trees regardless of `--paths` or `--limit`. It names a section the run reports (`ranked` too, with `all`); one it does not report, a count that is not a whole number, or use with `diff` or `completions` is an error. Alone it cannot tell `Nothing scanned` from clean: with no records in the window every count is 0 and the gate passes, so a job pointed at the wrong folder, or run before any session exists, goes green.

`--min-files N` sets the evidence the gate needs: after the report prints, `bigsister` exits 4 when fewer than N transcript files hold a record in the window, and says on standard error how many did against how many it needs. It counts files as `--json` counts each root's `files_with_records`, summed over the roots: a transcript file, or an OpenCode session, with at least one record in the window. The minimum counts files with records across everything the command scans, so with `all` the records of any one tool can meet it for every section; `0` sets no minimum. It outranks `--fail-on`: when both fail, the exit code is 4 and no section's count is named, since a count over too little evidence means nothing. Without it an empty scan exits 0, as before. N must be a whole number; use with `diff` or `completions` is an error.

`--on-write` keeps a report current whilst an agent works, for example `bigsister pipes --on-write` in a second terminal. It prints the report, then every `--on-write-interval` seconds (2 by default, 1 at least) checks the size and modified time of each file that report reads: each transcript file it lists, whatever its age, the SQLite stores, write-ahead logs and JSON files down to 4 folders below each session-store folder, Antigravity's conversation databases and subagent JSON files, and the `--prices` file. A new session file in a watched folder counts too. After a change it waits for a check that finds no further change, so a burst of writes prints one report, or for 5 checks in a row that find one, so a session that never pauses still gets a report every 5 checks. It reads only what the plain command reads and makes no network call. When the first run fails, it ends as the plain command does; a later run that fails prints its error on standard error and the watch goes on. A run refuses a SQLite session store whose write-ahead log holds records, as it does from the agent's first write until a clean stop, so such a session cannot be watched whilst its agent runs. On Unix, the file standard output is redirected to is left out of the checks, so reports written into a watched folder do not start the next; on Windows that file cannot be told apart, so redirect the output outside the folders the report reads. In VS Code's workspace storage folder, other extensions' JSON files can start a run too. Ctrl-C stops it and the process ends as interrupted (a Unix shell shows status 130). A closed standard output is found only when the next report is written, so after the reader closes, as `head` does, the watch runs until a write prints that report, then stops with status 0. It works with `--agent`, `--since`, the folder options, `--json` (one JSON object a report), `--markdown` and the price options, but not with `--sample`, which never changes, `--prices-update`, which would fetch on every run, `--csv` or `--html`, where a second report would break the table or the page, or `--fail-on` and `--min-files`, whose gates need a run that ends. Nor does it work with `live` and `stranded`, whose answers change when a process ends or a work tree changes, without a write to a file the report reads, or with `diff`, `baseline` and `completions`, which compare saved sets, write a file or read no transcript.

Exit codes: 0 success, 1 a runtime error such as a missing transcript folder, a bad `--since` or a `--fail-on` section the run lacks, 2 a usage error, 3 a `--fail-on` count exceeded, 4 fewer files than `--min-files`. `--on-write` stops with 0 at the first report after its output closes; Ctrl-C ends it as interrupted.

### In GitHub Actions

On a runner where a coding agent has worked, these steps put the report in the job summary, which needs no token permission, and fail the job when a section has more findings than you allow; the report reaches the summary whether or not the gate fails.

```yaml
      - name: Install bigsister
        run: |
          base=https://github.com/yungSNAT/BigSister/releases/download/v0.14.0
          asset=bigsister-0.14.0-x86_64-unknown-linux-musl.tar.gz
          curl -fsSLO "$base/$asset" && curl -fsSLO "$base/SHA256SUMS"
          awk -v f="$asset" '$2 == f' SHA256SUMS | sha256sum --check
          mkdir -p ~/.local/bin && tar -xzf "$asset" -C ~/.local/bin bigsister
      - name: Report token use and gate on it
        run: |
          status=0
          ~/.local/bin/bigsister all --since 24h --markdown --fail-on pipes=0 > bigsister.md || status=$?
          cat bigsister.md >> "$GITHUB_STEP_SUMMARY"
          exit "$status"
```

This repository's CI runs the second step on the sample, with `--sample` in place of `--since 24h`: the gate fails there, and CI checks that the exit code is 3 and the report reached the summary.

As written, this job passes when no record falls in the window. To enforce the gate, also require evidence, so that an empty scan fails with exit 4 instead:

```sh
~/.local/bin/bigsister all --since 24h --markdown --min-files 1 --fail-on pipes=0 > bigsister.md || status=$?
```

## Benchmark

On 17 December 2026, the published `bigsister` v0.7.0 release binary (static `x86_64-unknown-linux-musl`) was benchmarked offline on an idle Linux x86-64 host against agenttrace v0.11.0, CodeBurn v0.9.29 and tokscale v4.26.1 over 100 synthetic Claude Code sessions (6,000 replies, 20,417,000 tokens, 25,742,000 bytes), winning all 7 pre-registered rows against all 3 tools (21 of 21 head-to-head wins):

- Against agenttrace v0.11.0: 1.66x smaller binary (7,755,176 vs 12,872,280 bytes), 2.26x faster cold `--version` (12.864 vs 29.040 ms), 3.77x faster warm `--version` (0.986 vs 3.716 ms) with 6.47x lower peak RSS (932 vs 6,028 KiB), 2.82x faster scanning all 100 sessions (36.729 vs 103.598 ms) and 1.57x lower scan peak RSS (10,344 vs 16,224 KiB).
- Against CodeBurn v0.9.29: 6.25x smaller than `node_modules` alone (7,755,176 vs 48,454,527 bytes, excluding Node.js v22.23.5), 100.80x faster cold `--version` (12.864 vs 1,296.646 ms), 884.22x faster warm `--version` (0.986 vs 871.842 ms) with 175.78x lower peak RSS (932 vs 163,826 KiB), 52.09x faster scanning all 100 sessions (36.729 vs 1,913.371 ms) and 21.50x lower scan peak RSS (10,344 vs 222,388 KiB).
- Against tokscale v4.26.1: 4.19x smaller static musl binary (7,755,176 vs 32,479,280 bytes), 1.78x faster cold `--version` (12.864 vs 22.914 ms), 3.74x faster warm `--version` (0.986 vs 3.692 ms) with 4.12x lower peak RSS (932 vs 3,844 KiB), 13.21x faster stateless 100-session scan (36.729 vs 485.142 ms) and 2.21x lower scan peak RSS (10,344 vs 22,860 KiB). In a supplementary repeat where tokscale kept its persistent disk cache across trials (101.811 ms, 16,792 KiB), BigSister's stateless scan remained 2.77x faster with 1.62x lower peak RSS.

Offline parity passed across all 4 tools on all 4 token buckets (20,417,000 tokens), across 3 tools on session count (100 sessions for BigSister, agenttrace and CodeBurn; tokscale omits session counts) and across 3 tools on reply count (6,000 replies for BigSister, CodeBurn and tokscale; agenttrace omits reply counts). Earlier December runs (`main` commit `93779de1` on 12 December and v0.6.1 on 14 and 15 December) also won all 7 rows; [docs/transcript-scan-benchmark.md](docs/transcript-scan-benchmark.md) has the full tables, method, checksums and caveats.

## Privacy

Output holds tool, skill and MCP server names, model ids, reasoning effort labels, subagent types, compaction triggers, OTLP operation names, permission decision sources, reasons, rule sources and auto mode categories (as Claude Code's known values only), instruction file paths, hook names and labels, attachment types, entry points, command verb classes, the scanned folders, counts, sizes and times. Paths under your home folder start with `~`. Re-read and contested file paths, `live` session working folders and `stranded` work-tree paths appear only with `--paths`, and Git branch names only with `--by-branch`. `live` never prints message text, tool inputs, tool outputs or conversation titles; session ids, parent ids, entry points and stop reasons outside the safe alphabet print as `(other)`. `stranded` inspects Git repositories read-only (`GIT_OPTIONAL_LOCKS=0`, `GIT_NO_LAZY_FETCH=1`, `GIT_ALLOW_PROTOCOL=none`, `-c core.fsmonitor=false`) and writes no cache or lock files. OpenCode's database also holds account tokens and credentials: `bigsister` reads a copy of it in memory, SQLite refuses it a read of any table but `session`, `message` and `part`, and it takes no lock and opens, writes and creates no file beside the database. From OpenCode's first write after it starts until its write-ahead log is emptied, as on a clean stop, the log holds records and the database counts as unreadable: the report says why beside the count, and the remedy is to quit OpenCode and run again. A killed OpenCode leaves the database unreadable until it next starts and stops cleanly. A tool or skill name, model id, effort label, subagent type, compaction trigger or OTLP operation name that is not letters, digits and `_`, `-`, `.` or `:` prints as `(other)`, as does a Git branch unless each of its `/`-separated parts is. A verb class or hook label prints only the name of a program found on your machine (a common command, a common PowerShell cmdlet, a program on `PATH` or an existing script); anything else prints as `(other)`, so labels can differ between machines. A script written as a network share path, such as `\\host\share\run.ps1`, is never looked up on disk, because the lookup would contact that host; only its file name is checked. A path your system maps to a network location, such as a drive letter mapped to a share or an automounted folder, is looked up like a local path. Read the output before you share it.

`--by-folder` names each transcript folder as the report's list of folders already does; it reads nothing more.

Nothing is fetched unless you pass `--prices-update`. With it, `bigsister` runs `curl` once, without a shell and with fixed arguments, for an anonymous HTTPS GET of `https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json`, following at most 2 redirects, each to an HTTPS address. Each request carries the User-Agent `bigsister/<version>` and curl's `Accept: */*`, and nothing about your transcripts, folders, models, account or machine; no cookie or other header is added, and `curl` reads no config file. The server sees your IP address, as for any download. If your environment sets a proxy, `curl` goes through it: the proxy sees your IP address and the address fetched, the server sees the proxy's, and any credentials in the proxy setting go to the proxy. `curl` also follows your environment's other settings for it, such as `NO_PROXY` and, outside Windows, the CA certificate settings `CURL_CA_BUNDLE`, `SSL_CERT_FILE` and `SSL_CERT_DIR` (Windows' `curl.exe` uses Schannel, which ignores them); whatever file a changed CA setting lets through must still pass every check above. On Windows `bigsister` runs `curl.exe` from the System32 folder, never from `PATH` or the current folder; elsewhere it runs the first `curl` in an absolute folder on `PATH`, skipping empty, `.` and other relative entries, which would search the current folder, and when there is none the fetch fails with the warning 'curl not found'.

The tests run on synthetic fixtures. They plant sentinel strings in message text, tool inputs, tool outputs and hook commands, and in a probe of each way found so far that input text could reach a verb class, hook label or path, then check that none reaches the output in any letter case.

## Limits

Claude Code's, Codex's, Gemini CLI's and Qwen Code's transcript formats are undocumented and change between releases; Gemini CLI's and Qwen Code's are read as versions 0.69.0 and 0.28.0 wrote them on 19 November 2026, and Gemini CLI's older `.json` sessions are not read. Codex `/side` conversations are ephemeral forks that Codex does not write to rollout JSONL files, so `bigsister` cannot reconstruct them from saved transcripts (and does not scrape undocumented internal SQLite logs); when OTLP export is enabled, `--otlp-root` ingests exported spans without claiming complete `/side` attribution. The Antigravity reader looks for `transcript_full.jsonl` in each conversation's `.system_generated/logs` folder and falls back to `transcript.jsonl`. The format is undocumented. OTLP spans follow the GenAI semantic conventions as at November 2026, which are still in development; spans carry no message text or tool input, so OTLP files feed only `models` and `tools`, with no result sizes, cascades or retry churn, and unreported cache counts are priced as uncached input. `bigsister` skips lines it cannot parse and reports how many it skipped, along with Codex commands whose results it could not pair (`codex_commands_not_paired`). [docs/DESIGN.md](docs/DESIGN.md#inputs) defines how each format is read, paired and deduplicated, and how each measure is taken.

For full usage and cost totals, use a dedicated usage counter. Comparable third-party tools and [Claude Code](https://github.com/anthropics/claude-code) 2.1.323 `/usage` report priced setup waste, cache rehydration, unused tool schemas and skills, lower-cost model suggestions or hook failures and blocks, and comparable tools export records as JSON or CSV. None documented reporting test failures hidden by a pipe, polls split from reruns after an edit, re-reads after a compaction or per-hook duration percentiles from saved transcripts without telemetry. Claude Code's `/usage`, [`/doctor`](https://code.claude.com/docs/en/skills), [`/skill-doctor`](https://code.claude.com/docs/en/commands) and Codex's `/status` are built in, where `bigsister` needs an install; `bigsister` reads past transcripts across the supported agents in one report without a model. Claude Code's [OpenTelemetry](https://code.claude.com/docs/en/monitoring-usage) event `claude_code.hook_execution_complete` and span `claude_code.hook` (the span only under detailed beta tracing) give each hook event's cancelled hooks and the duration of all its matching hooks together, for sessions run with telemetry on; `bigsister`'s `hooks` section adds timeouts and each hook's median, 90th percentile and maximum, from transcripts already saved.

### Hermes Agent, Reformed Agent and OpenClaw totals

BigSister reads the token use that Hermes Agent, its Rust rewrite Reformed Agent and OpenClaw keep in their SQLite session stores (`--agent hermes`, `--agent openclaw`), for cost by model; OpenClaw's sessions also count in `tools` and `contested`. Each store is read from a copy in memory, so quit the agent or its gateway first: a store whose write-ahead log holds records is reported as unreadable.

Hermes Agent keeps one set of totals for each session, counted at the time the session started: a session started before `--since` is left out whole, and one started after it counts whole. BigSister assumes that a child session, which Hermes Agent starts when it compresses a session's context, holds only its own usage, not its parent's. The totals do not give the size of any one prompt, so a session on a model priced by prompt size is unpriced. A session found in several Hermes Agent stores counts once; one also in a Reformed Agent `sessions.db` counts there too, since that file holds only the calls Reformed Agent made.

## Frequently asked questions

### How do I find out where my Claude Code tokens went?

Install BigSister and run `bigsister all`, which scans the last 7 days of local transcripts. The report opens with the largest estimated costs it can rank, then gives each measure its own section.

### Does BigSister send my transcripts anywhere?

No, it reads them on your machine and makes no network call unless you pass `--prices-update`. That option fetches a public price file and sends nothing about your transcripts. The report holds names and paths, so read it before you share it.

### Does BigSister work with Codex, Antigravity and Hermes Agent?

Yes, though each has fewer measures than Claude Code. Codex and Antigravity feed sections such as `pipes`, `polls` and `contested`, and Hermes Agent feeds cost by model. The table under [Use](#use) lists the agents for each section.

### Can BigSister tell me my exact bill?

No, its dollar figures are an illustration. Most sections estimate tokens as characters divided by 4 and price them at the model's uncached input rate.

### Can I try it without my own transcripts?

Yes, run `bigsister all --sample`. It reads synthetic sessions built into the program, opens none of your folders and writes no file.

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md) for the pull request process, test policy and privacy contract. `rust-toolchain.toml` pins the compiler. CI runs these on Linux, macOS and Windows:

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

The fuzz target in `fuzz/` feeds any bytes to the transcript reader and every detector as Claude, Codex, pi, Gemini, Qwen, Antigravity, Cline, OTLP and OpenCode transcripts (plain and compressed), `diff`, and the text, JSON and CSV report renderers. CI runs it for 5 minutes every Monday. It needs a nightly toolchain and `cargo install cargo-fuzz`; run it with `cargo +nightly fuzz run transcript`. A crash leaves its input in `fuzz/artifacts/`; turn it into a test before fixing it.

## Earlier versions

BigSister was called ShaphansAudit at v0.1.0 (executable `shaphan`, repository `yungSNAT/ShaphansAudit`); [RELEASE_NOTES.md](RELEASE_NOTES.md) lists what changed in v0.2.0 for an existing v0.1.0 install.

For v0.1.0, run `shaphan`. That release predates `context`, `tools`, `cache`, `models`, `ranked`, `diff`, `--sample` and the pi, OpenCode, Gemini CLI and Qwen Code readers.

## Credits

The banner's lettering uses Cascadia Mono and Besley glyphs (SIL OFL 1.1); its coin emblem is hand-drawn pixel art.

## Licence

Apache-2.0; see [LICENSE](LICENSE). If you redistribute this work or build on it, keep the attribution in [NOTICE](NOTICE).

Earlier versions, including the 0.1.0 release, stay under the licence they were released with, FSL-1.1-ALv2; each becomes available under Apache-2.0 2 years after it was made available.

---

<p align="center"><sub>(John 6:12, <a href="https://netbible.org">NET</a>)<br>Made by <a href="https://github.com/yungSNAT">yungSNAT</a>. <i>Ad gloriam eius, non meam.</i></sub></p>
