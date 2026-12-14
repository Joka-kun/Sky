<h1 align="center"><img src="site/assets/sky-logo.svg" width="280" alt="Sky"></h1>
<p align="center"><strong>Beyond the limits.</strong><br>Scoped workers. Explicit checks. Verifiable delivery.</p>
<p align="center"><a href="docs/QUICKSTART.ru.md">Установка на русском</a> · <a href="docs/sky-rs-port.md">CLI and MCP</a> · <a href="docs/PLATFORMS.md">Platforms</a> · <a href="docs/RUN-DIAGNOSTICS.ru.md">Диагностика и токены</a> · <a href="docs/RESEARCH.md">Research</a> · <a href="docs/DEVELOPMENT.ru.md">Development</a> · <a href="https://github.com/teo-nex/Sky/releases/latest">Latest release</a></p>

Sky is an experimental execution layer for AI coding agents. A parent delegates a bounded task to a worker with a dedicated context and workspace, then receives the artifact and verification evidence.

Sky targets **50–99% fewer tokens** on tasks where a worker can complete a bounded change with a small context. In the 4.8.9 Linux study, Sky used **30.9% fewer input and output tokens than clean Codex** and **78.5% fewer than the personal Codex profile**. The upper target of 99% remains unverified in this study.

## Sky v5 Beta

[Download Sky v5 Beta](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.5.0.2) · [Установка и работа через SSH](docs/SKY-5-REMOTE.ru.md)

Delegate from a Mac to a Linux project over SSH without cloning the project on the Mac. Install the same 5.0 build in a separate directory on each machine. Register a named target and pin the server policy that defines files, checks and job limits. Review the returned candidate before transferring any changes. Model access can stay on the controller or run on the server.

Headless ChatGPT and Google Cloud Vertex AI login uses a browser on a second machine and an SSH tunnel. Google requires a Desktop OAuth client and a Vertex AI project. You can also configure named OmniRoute and Oh My Pi profiles. Keep [4.9.2](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.4.9.2) in its own directory for rollback. Headless authentication was tested with fixtures. Live ChatGPT and Google account consent remains unverified. The historical benchmark numbers above cover earlier builds.

This build reduces redundant parent requests over SSH and removes repeated task text from worker briefings. Cost and task acceptance vary with the model, cache and workload. Check both parent and worker usage on your own tasks before switching from 4.9.2.

## Install Sky v5 Beta

1. Download the native archive for **macOS Apple Silicon**, **Windows x64** or **Linux x64** and the accompanying `SHA256SUMS` from the public GitHub release. Verify the archive, extract it and install `sky-rs` into a new directory. [Release downloads](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.5.0.2) · [Пошаговая установка](docs/QUICKSTART.ru.md)
2. Choose the check engine and sign in to ChatGPT with `setup --chatgpt`. macOS can run checks in its native sandbox. Windows and Linux can use a running Docker engine with a pinned Linux toolchain image. Linux also supports local Podman. You can configure an API provider instead of signing in to ChatGPT. [Setup options](docs/sky-rs-port.md#configure-a-check-engine-and-model)
3. Run `doctor` and look for `"ok": true`. For Codex, run `agent-config --codex` once, then open a fresh session in your existing project. For another stdio MCP client, use the `mcp` settings printed by `agent-config`. Look for `sky_delegate` in the client's tool list.

Ask your agent to use Sky for a real task. Give it the files it may change and a command that should pass. Sky returns a candidate and the check results. Review the changes before applying them. On Windows, transfer the reviewed changes manually. If the MCP client disconnects, use the same project and request ID to retrieve the worker’s receipt. [MCP request and recovery](docs/sky-rs-port.md#delegate-a-task-through-mcp)

Beta 4.9.2 closes temporary WebSocket connections as soon as overlapping requests complete. If you run the optional bridge, replace `sky-responses-ws.mjs` with the copy from the new archive and restart the bridge.

Beta 4.9.1 reorganizes the native runtime, streams stage hashes during preparation and verification, and preserves the recorded outcome if a client disconnects. [Runtime architecture](docs/ARCHITECTURE.ru.md)

Beta 4.9 preserves file ownership and access rules when applying reviewed changes, restores interrupted MCP delegations and records usage on streamed refusals. Container image preparation verifies the image before publishing its tag.

## Skybench results for 4.9

Pi + Sky 4.9 passed **47 of 49 attempts (95.9%)** across 19 tasks. Pi alone passed 49, Pi + Sky 4.8.9 passed 47, and both Codex controls passed 49. At the study's fixed API rates, Pi + Sky 4.9 cost **54.1–54.6% less than Pi alone** across all attempts, including failed attempts and worker calls. Cached input accounted for 56.2–62.2% of its input tokens.

The original grader scored Pi + Sky 4.9 at 41/49. It rejected supported wording and citations in six answers. The corrected rules were applied to every client. Two fresh booking runs passed and are reported separately. [Study report (RU)](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.4.9/BENCHMARK.ru.md) · [Results and costs (JSON)](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.4.9/BENCHMARK.json)

## Skybench results for 4.8.9

The four configurations ran the same 19 tasks on Linux, with 49 attempts each. Costs use fixed API rates and include unsuccessful attempts. Both Sky rows include the Sol 6.2 parent (`xhigh`) and Luna 6 worker (`high`). Both Codex profiles ran Sol 6.2 at `xhigh`.

| Configuration | Passed public and hidden checks | Total API-equivalent cost | Median time including waits |
| --- | ---: | ---: | ---: |
| Sky 4.8.9 | 45/49 | $0.79945–$0.80342 | 44.3 s |
| Sky 4.8.8 | 38/49 | $1.09038–$1.10600 | 56.1 s |
| Codex, clean profile | 44/49 | $1.80947 | 55.3 s |
| Codex, personal profile (Bloated) | 45/49 | $4.50621 | 54.1 s |

4.8.9 passed every case 4.8.8 passed and seven more. On this set it cost 26.3–27.7% less than 4.8.8 and 55.6–55.8% less than clean Codex. All four misses were in document research. The price ranges reflect missing cache-read counts in some Luna responses. The release includes the full report and per-request data. [Report (RU)](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.4.8.9/BENCHMARK.ru.md) · [Data (JSON)](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.4.8.9/BENCHMARK.json)

Package qualification for 4.8.9 covered clean installation, `doctor`, MCP registration, delegation and cancellation on all three platforms. Those checks use a local model fixture. On Windows, Docker checks in 4.8.9 could reject projects with long file names or many subdirectories. [Platform details](docs/PLATFORMS.md) · [Qualification (JSON)](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.4.8.9/QUALIFICATION.json)

<details>
<summary>Earlier beta releases and studies</summary>

In 4.8.8, the worker can inspect read-only binary inputs in small pages of hex bytes with offsets. This lets it identify a file format from the data in the project. A run started before setup now reports the missing setup even when disk space is low.

Sky 4.8.7 introduced checked glTF animation-track edits. It preserves Responses history while the worker model stays the same and reduces parent calls while waiting for a terminal result. Worker promotion to Terra is experimental. Include a format validator and a check of the requested behavior when generating assets.

On the four Linux Skybench practical tasks, Sky 4.8.7 and solo Codex both passed all four independent checks. Recorded usage priced at standard API rates totaled $0.10268 for Sky and $0.19386 for solo. Two overloaded parent requests returned no provider usage. Both waits are included in the observed timings. [Benchmark and limitations](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.4.8.7%2Brelease.1/BENCHMARK.ru.md).

The [4.6 release](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.4.6) retains the Python-based distribution. Historical savings in [RC2 Study 2](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.3-rc.2%2Bstudy.2) apply to that version and its study tasks.

</details>

## Agent First · headless

With shared registration, the parent calls `sky_delegate` with the active project and task scope. Sky returns a candidate for explicit review. The [project-local MCP setup](docs/sky-rs-port.md#task-and-mcp-commands) lets the operator pin scope, checks and budgets ahead of time.

For short questions that can be answered from the conversation, the parent can answer directly when delegation is optional. For a requested Sky task, pass the scope and acceptance check once. A terminal receipt identifies the candidate and the checks that ran. Verify the delivered content against any additional user requirements.

## How it works

1. **Contract** — define the task, inputs, allowed changes and checks.
2. **Execution** — the worker reads its inputs, edits in a scoped workspace and runs checks.
3. **Delivery** — retain the result and evidence for independent review.

In the historical v359 Sky/mini-SWE-agent comparison, the parent is deterministic and uses no model tokens. Both workers receive identical public files and read them independently; source preloading is disabled. This setting measures the execution systems under matched task conditions, separately from broader parent-agent studies.

## Historical platform snapshots

| Platform | Agent | Research executor | Source snapshot |
| --- | --- | --- | --- |
| macOS | Original research runtime | Dedicated OCI research environment | [`research/sky-mini-oci-fullfeatures-v349`](https://github.com/teo-nex/Sky/tree/c4cbb58db03fa20c83d2fb923451ab41df5db4ea) |
| Linux | Native ELF, project-capable v359 | Linux OCI | [`research/sky-linux-project-v359`](https://github.com/teo-nex/Sky/tree/23da18aef0b19d7c444bbf147b4e982979832e54) |
| Windows | Native PE and Python 3.13, project-capable v359 | Linux OCI through Docker Desktop | [`research/sky-windows-project-v359`](https://github.com/teo-nex/Sky/tree/21557e58f9f58cee3f14259c5be3a1c636eb292e) |

The native packages ship the Rust client from `crates/sky`. The `beta/` directory contains the earlier Python distribution. On Windows the current client runs natively and executes container checks in Linux. [Current platform details](docs/PLATFORMS.md)

The table links to the original commits. The repository also contains source manifests for Linux and Windows and a separate qualification record for the Windows cleanup update. [Linux manifest](research/project-v359-linux/SOURCE-PROOF.json) · [Windows manifest](research/project-v359-windows/SOURCE-PROOF.json) · [Windows cleanup record](docs/WINDOWS-CLEANUP-v355.md)

## Research edition — English + Русский

**[Read the full report](docs/research/REPORT.en.md)** · **[Полная русская версия](docs/research/REPORT.ru.md)**

[Archived HTML in English](site/research/en/index.html) · [Архивный HTML на русском](site/research/ru/index.html) · [English PDF](site/research/downloads/sky-research.en.pdf) · [PDF на русском](site/research/downloads/sky-research.ru.pdf)

Fourteen chapters cover tasks, matched conditions, accounting, quality, token mechanisms, historical experiments, platform failures and validity limits. Both languages use the same [accepted aggregate dataset](research/evidence.json).

The historical **v359** controlled engineering cohort has **24 authored Python tasks**, 192 executions and 96 pairs, comparing Sky with mini-SWE-agent using Luna and DeepSeek on Windows and Linux hosts. Both agents receive identical public files and read them independently, without source preload.

| Host / model | Sky logical tokens | mini logical tokens | Sky / mini ratio [pointwise 95% CI] | Functional Sky / mini | Strict Sky / mini |
| --- | ---: | ---: | --- | --- | --- |
| Windows / Luna | 309,713 | 449,152 | 0.690× [0.539–0.856] | 24/24 · 24/24 | 24/24 · 24/24 |
| Windows / DeepSeek | 483,398 | 1,352,492 | 0.357× [0.246–0.514] | 24/24 · 24/24 | 24/24 · 22/24 |
| Linux / Luna | 227,103 | 434,387 | 0.523× [0.456–0.606] | 24/24 · 24/24 | 24/24 · 23/24 |
| Linux / DeepSeek | 395,883 | 1,058,090 | 0.374× [0.314–0.448] | 24/24 · 24/24 | 24/24 · 22/24 |

**Read the ratio:** `Sky tokens ÷ mini tokens`. `0.690×` means 69% of mini’s total, or 31% fewer logical tokens. It is not a version number. The four rows repeat the same task identities on distinct host/platform configurations; they do not measure a causal Windows-versus-Linux effect.

Task-cluster bootstrap: 20,000 samples, seed 359332; four strata analysed separately. The five strict failures were mini bytecode writes outside the permitted scope, **not functional failures**. All functional checks passed, creating a ceiling: equal population quality is not established. Logical tokens are not financial cost. The authored bank is not a clean external holdout or a real-repository benchmark.

The [historical chapter](site/research/en/lineage.html) also inventories recovered campaigns from **8–16 October 2026**, including original result/grade artifacts and older source copies. [Archive inventory](research/historical-index.json) · [CSV](site/research/downloads/historical-index.csv). These counts are preservation evidence, not newly audited performance results or measurements of the current beta. The first-ever canonical Sky source has not been established.

The report also includes the earlier 2,113-pair native-worker study, separate MBPP function cohorts, negative results and preserved unknown usage. These belong to different versions and are not pooled. For that historical research cohort, five external repository evaluators were qualified and **external model results were zero**. The multilingual repository integration record belongs to Beta.2. [Historical integration record](docs/CLOSED-BETA.md)

Exact project-capable sources: [Linux v359](https://github.com/teo-nex/Sky/tree/23da18aef0b19d7c444bbf147b4e982979832e54) (`23da18a`) and [Windows v359](https://github.com/teo-nex/Sky/tree/21557e58f9f58cee3f14259c5be3a1c636eb292e) (`21557e5`). These research measurements remain tied to those historical snapshots; they are not measurements of the unified beta.

Raw model traces, credentials, private graders, complete task banks and reference patches are excluded from this edition. Aggregate publication does not imply a fully independently reproducible benchmark release. [Methods and release boundaries](docs/RESEARCH.md).

## Development and presentation

Start with the [development notes](docs/DEVELOPMENT.ru.md), [native build provenance](docs/RESEARCH-NATIVE-v351.ru.md) and [original snapshot notes](docs/RESEARCH-BUILD-v348.ru.md). For the current beta, follow the [native installation guide](docs/sky-rs-port.md). Historical instructions still apply only to their named snapshots.

GitHub hosts the documentation and release downloads. To view the local HTML prototype, run `python3 -m http.server 8080 --bind 127.0.0.1 --directory site` from the repository root and open `http://127.0.0.1:8080/`. [Prototype files](site/) · [Design tokens and assets](docs/DESIGN.md)
