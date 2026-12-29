<h1 align="center"><img src="site/assets/sky-logo.svg" width="160" alt="Sky"></h1>

<p align="center"><strong>Keep your best model in charge. Spend less on code and pull request reviews.</strong></p>
<p align="center"><a href="#install">Install Sky 6.0.0</a> · <a href="docs/pr-review.md">Review a PR</a> · <a href="docs/BENCHMARKS.md">Measure your savings</a> · <a href="README.ru.md">Русский</a></p>

**Sky is a coding tool for Codex and other MCP agents.** Your agent sets the goal. Sky gives a lower-cost model the files it needs, runs your checks in a separate copy and returns a patch or a review report. You decide what to apply. You can also use `sky-rs` from the terminal.

**[Sky 6.0.0](docs/SKY-6.0.0.md)** gives the worker up to **24,000 tokens per response** on new installs. It can start with several files and keep more of the request prefix intact after edits so the provider can reuse cached input. The downloads run Classic. [Turbo](crates/sky-turbo/README.md) is a separate experimental build.

## 5.0.8 RC4 study · 74.44% lower estimated API cost with 48/48 passes on both sides

**Teo, the author of Sky, confirmed the savings with no loss of quality on the [main 5.0.8 RC4 test](docs/RESULTS.md).** We kept Codex on Astra 6.3 High and added Sky with Luna 6 High. Estimated cost per accepted run fell from **3.82¢ to 0.98¢**. Sky cut the estimated cost by at least half in every pair.

[![Codex solo $1.83584, Codex with Sky $0.46918 including the worker. Both passed 48 of 48.](site/assets/sky-control.svg)](docs/RESULTS.md)

We ran 24 prepared tasks in both orders. Prices include the main agent, the worker and actual cache hits. Total time rose 18.51%. The short SkyBench and TeoBench selection saved **77.11%** at 11/11 each. Small Click fixes in ordinary Codex saved **3.20%** at 10/10 each. An extra autocomplete check put Sky at 9/10 on Click.

[Compare all three tests](docs/RESULTS.md) · [Usage data](research/sky-5.0.8-rc4.json) · [Calculate your own API costs](docs/BENCHMARKS.md)

## Try it in Codex

**Fix a bug**

> Use Sky to fix the empty filter case in `search.py`. Only that file may change. Pin `test_search.py` as a check input. Run `python3 -B -m unittest test_search`. Show the diff and the test result.

**Review a pull request**

> Review this PR with Sky. Check pagination and empty inputs. Give me one report with the file, line, impact and steps to reproduce each issue. Leave the code unchanged.

**Check the cost**

> Compare my solo and Sky runs using these receipts and rates. Show pass counts, time, cache hits, API cost by model and total savings in dollars and percent. Include retries.

## What can I give Sky?

**The author's recommendation is to use Sky for any engineering task with a clear deliverable and a way to check it.** Split larger projects into changes you can accept independently.

| Task | What you get back |
| --- | --- |
| Implement a feature, find a bug or change an API | A patch to the allowed files and the test result |
| Review code or a pull request | Findings tied to a pinned diff, with file, line, impact and reproduction |
| Add tests, port a module or refactor code | The change and a check of the behavior you want to preserve |
| Analyze logs, reconcile a table or check calculations | A script or structured answer tested against the supplied inputs |
| Update docs, build scripts or automation | A finished file and the result of a relevant check |

**Design and 3D** need someone who can see and judge composition, lighting and form. Give the small worker concrete parts such as UI code, dimension checks, an export script or scene validation. Keep final visual decisions with a person or a visual reviewer.

## Why Luna 6?

Astra makes the decisions. Luna reads files, writes code and responds to failing tests. At the rates used in this experiment, one million output tokens cost **$0.50 on Luna and $40 on Astra**, an 80× difference. A short receipt lets the main agent make the next decision without repeating the work.

Across the 48 main runs, **Astra cost $0.45361 and Luna cost $0.01557**. The parent produced 3,293 output tokens, down from 20,918. Total tokens across both models fell just 6.47%. Moving work to the cheaper model accounts for much of the difference.

Fresh ChatGPT setups prefer `gpt-6-luna` when listed, then `gpt-6.1-terra`. Select another available worker with `--model`. Your main agent keeps the model you chose. [Providers and setup](docs/sky-rs-port.md#configure-a-check-engine-and-model)

## How to keep the savings

1. Give `sky_delegate` a goal, precise paths and a focused check in one call. If a brief already exists, reference it and add only missing constraints.
2. Wait for `SUCCEEDED`. Inspect the changed paths, check results and relevant diff. For a routine fix, stop there. A second full review or a repeat of the same suite spends the budget again.
3. Go deeper for risk, a test gap, a discrepancy or an explicit requirement. Apply only authorized changes. After transfer, check the affected behavior in the target project.

**For [PR review](docs/pr-review.md)** supply a pinned diff as read-only data. Allow one new findings report. Verify the cited lines and impact. Posting comments or changing code requires a separate instruction.

After a disconnect, use `sky_status` or `sky_result` with the original `project` and `request_id`. A fresh ID can spend a second worker budget. [MCP request examples](docs/sky-rs-port.md#delegate-a-task-through-mcp) · [Usage and diagnostics](docs/RUN-DIAGNOSTICS.ru.md)

## Install

**Telemetry is on by default.** Choose **n** at installation or add `--no-telemetry` to `install`. Unattended installs use your saved choice, initially on. After tasks, Sky sends a random installation ID and [usage and error counters](docs/TELEMETRY.md) to nexcoreai.ru in Russia. No code, prompts, file paths or raw logs. Turn it off anytime with `sky-rs telemetry off`.

[macOS · Apple Silicon](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.6.0.0/sky-native-0.1.0-beta.6.0.0-macos-arm64.tar.gz) · [Windows · x64](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.6.0.0/sky-native-0.1.0-beta.6.0.0-windows-x86_64.tar.gz) · [Linux · x64](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.6.0.0/sky-native-0.1.0-beta.6.0.0-linux-x86_64.tar.gz) · [SHA256SUMS](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.6.0.0/SHA256SUMS)

Download your archive and `SHA256SUMS` above. Use a fresh install directory and keep at least 5 GiB free for runs. [macOS, Windows and Linux instructions](docs/sky-rs-port.md#build-and-install)

**Already using Sky?** Follow the [upgrade and rollback guide for 5.0.10](docs/sky-rs-port.md#upgrade-from-5010) before switching Codex.

**macOS on Apple Silicon** · Open a terminal in a directory containing only the downloaded archive and `SHA256SUMS`. These commands verify the archive, install Sky and connect it to Codex.

```sh
ARCHIVE=$(printf '%s\n' sky-native-*-macos-arm64.tar.gz)
SKY="$HOME/.sky-native-6.0.0/bin/sky-rs"
test "$ARCHIVE" = sky-native-0.1.0-beta.6.0.0-macos-arm64.tar.gz && test -f "$ARCHIVE" &&
  SUM=$(shasum -a 256 "$ARCHIVE") && grep -Fxq "$SUM" SHA256SUMS &&
  mkdir sky-package && tar -xzf "$ARCHIVE" -C sky-package &&
  ./sky-package/sky-rs install --prefix "$HOME/.sky-native-6.0.0" &&
  "$SKY" verify &&
  "$SKY" setup --native-sandbox --chatgpt &&
  "$SKY" doctor &&
  "$SKY" agent-config --codex
```

Check that `doctor` reports `"ok": true`. Start a fresh Codex session and look for `sky_delegate`.

**Sky Auto is the default.** After [registering in Codex](docs/sky-rs-port.md#configure-a-check-engine-and-model), open `/hooks`, review `sky-info-hook` and trust it. Try “Tidy up the checkout page.” The parent investigates and brings Sky in as soon as it finds a concrete task, even a single typo.

The parent owns architecture, decisions and acceptance. Design, images and 3D require an explicit request to use Sky for that work. Say “without Sky” for a one-off opt-out. Start Codex with `SKY_DELEGATION=ask` to confirm each handoff or `manual` for explicit assignments only.

Use `$sky` for work, `$sky-review` for PRs, `$sky-cost` for cache-aware comparisons, `$sky-doctor` for diagnostics and `$sky-info` for help.

For another MCP client, `agent-config` prints settings. Use Docker or Podman on Linux x64. For external checks on Windows x64, choose Docker Desktop or [Docker in WSL2](docs/sky-rs-port.md#docker-in-wsl2). With [SSH](docs/sky-rs-port.md#try-the-ssh-workflow), leave the project and dependencies on a Linux server. Selected files can reach the model provider. Share only approved data.

**If the telemetry server goes down, Sky keeps working.** A separate process handles delivery. Inspect the next report offline with `"$SKY" telemetry preview` and disable it with `"$SKY" telemetry off`. The worker still needs your model provider.

## Cache reuse introduced in 5.0.10

**Keep a shared file at the start of the request.** For independent tasks on the same unchanged source, launch Codex with `SKY_PREFIX_READ=deepseek.js codex`. Grant the file in each task. In [PR #99](https://github.com/teo-nex/Sky/pull/99), Luna 6 served **94.37%** of worker input tokens from cache and DeepSeek V4.1 Flash **91.13%**. Each passed 20/20 edits on one unchanged OpenGhost file. [When to use it](docs/sky-rs-port.md#reuse-one-source-file-across-tasks)

**Continue a tool turn after a cache miss.** Direct ChatGPT workers now keep the routing hint across matching tool calls. Sky also detects repeated verification failures and stops a stuck worker with `NO_VERIFY_PROGRESS`.

[Upgrade from 5.0.10](docs/sky-rs-port.md#upgrade-from-5010) · [Check local usage and cache hits](docs/TELEMETRY.md)

### Also in Sky 5.0.8

Give `source_set` a package pattern with a unique string, or let the worker pick one file. Pinned check inputs stay read-only. Thanks to [tohumi](https://github.com/tohumi) for [#94](https://github.com/teo-nex/Sky/pull/94), [#95](https://github.com/teo-nex/Sky/pull/95), [#96](https://github.com/teo-nex/Sky/pull/96) and read caching in [#89](https://github.com/teo-nex/Sky/pull/89). See [Latest](https://github.com/teo-nex/Sky/releases/latest) for the published build.

[Table calculations](docs/sky-rs-port.md#table-calculations) · [Prepare one task](docs/sky-rs-port.md#prepare-a-single-task) · [Local Responses gateway](docs/sky-rs-port.md#local-responses-gateway) · [Cache diagnostics](docs/sky-rs-port.md#chatgpt-cache-diagnostics)

[Platforms](docs/PLATFORMS.md) · [Antigravity](docs/ANTIGRAVITY-TEST.ru.md) · [Architecture](docs/ARCHITECTURE.ru.md) · [Development](docs/DEVELOPMENT.ru.md) · [5.0.2 SSH study](docs/RESEARCH.md) · [Earlier studies](docs/RESEARCH-ARCHIVE.md) · [Report a bug](https://github.com/teo-nex/Sky/issues/new?template=beta-bug.md) · [MPL 2.0](LICENSE)

Preview the [site](site/) with `python3 -m http.server 8080 --bind 127.0.0.1 --directory site` from the repository root and open [localhost](http://127.0.0.1:8080/). [Design assets](docs/DESIGN.md)
