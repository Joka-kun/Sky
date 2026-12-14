# Earlier Sky studies and releases

[Current v5 study](RESEARCH.md) · [Исследование v5](RESEARCH.ru.md)

These results belong to the versions and workloads named below. The model, parent agent and grading rules changed between studies.

## Native 4.9 series

Beta 4.9.2 closes temporary WebSocket connections as soon as overlapping requests complete. If you run the optional bridge, replace `sky-responses-ws.mjs` with the copy from the matching archive and restart the bridge.

Beta 4.9.1 reorganizes the native runtime, streams stage hashes during preparation and verification, and preserves the recorded outcome if a client disconnects. [Runtime architecture](ARCHITECTURE.ru.md)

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

Independent regrading agreed on all 196 outcomes. 4.8.9 passed every case 4.8.8 passed and seven more. On this set it cost 26.3–27.7% less than 4.8.8 and 55.6–55.8% less than clean Codex. All four misses were in document research. The price ranges reflect missing cache-read counts in some Luna responses. The release includes the full report and per-request data. [Report (RU)](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.4.8.9/BENCHMARK.ru.md) · [Data (JSON)](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.4.8.9/BENCHMARK.json)

Package qualification for 4.8.9 covered clean installation, `doctor`, MCP registration, delegation and cancellation on all three platforms. Those checks use a local model fixture. On Windows, Docker checks in 4.8.9 could reject projects with long file names or many subdirectories. [Platform details](PLATFORMS.md) · [Qualification (JSON)](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.4.8.9/QUALIFICATION.json)

### Tokens and cost

| Configuration | Input tokens (including cached reads) | Output tokens | Input + output |
| --- | ---: | ---: | ---: |
| Sky 4.8.9, parent and worker | 2,669,582 | 60,167 | 2,729,749 |
| Codex, clean | 3,866,060 | 81,739 | 3,947,799 |
| Codex, personal profile | 12,598,502 | 112,935 | 12,711,437 |

Across all attempts, Sky used 30.9% fewer tokens than clean Codex and 78.5% fewer than the personal profile. Against clean Codex the corresponding API-equivalent cost reduction was 55.6–55.8%. Model rates and the cached share of input affect that figure.

## Earlier releases

In 4.8.8, the worker can inspect read-only binary inputs in small pages of hex bytes with offsets. This lets it identify a file format from the data in the project. A run started before setup now reports the missing setup even when disk space is low.

Sky 4.8.7 introduced checked glTF animation-track edits. It preserves Responses history while the worker model stays the same and reduces parent calls while waiting for a terminal result. Worker promotion to Terra is experimental. Include a format validator and a check of the requested behavior when generating assets.

On the four Linux Skybench practical tasks, Sky 4.8.7 and solo Codex both passed all four independent checks. Recorded usage priced at standard API rates totaled $0.10268 for Sky and $0.19386 for solo. Two overloaded parent requests returned no provider usage. Both waits are included in the observed timings. [Benchmark and limitations](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.4.8.7%2Brelease.1/BENCHMARK.ru.md).

The [4.6 release](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.4.6) retains the Python-based distribution. Historical savings in [RC2 Study 2](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.3-rc.2%2Bstudy.2) apply to that version and its study tasks.

## Historical platform snapshots

| Platform | Agent | Research executor | Source snapshot |
| --- | --- | --- | --- |
| macOS | Original research runtime | Dedicated OCI research environment | [`research/sky-mini-oci-fullfeatures-v349`](https://github.com/teo-nex/Sky/tree/c4cbb58db03fa20c83d2fb923451ab41df5db4ea) |
| Linux | Native ELF, project-capable v359 | Linux OCI | [`research/sky-linux-project-v359`](https://github.com/teo-nex/Sky/tree/23da18aef0b19d7c444bbf147b4e982979832e54) |
| Windows | Native PE and Python 3.13, project-capable v359 | Linux OCI through Docker Desktop | [`research/sky-windows-project-v359`](https://github.com/teo-nex/Sky/tree/21557e58f9f58cee3f14259c5be3a1c636eb292e) |

The native packages ship the Rust client from `crates/sky`. The `beta/` directory contains the earlier Python distribution. On Windows the native client runs natively and executes container checks in Linux. [Current platform details](PLATFORMS.md)

The table links to the original commits. The repository also contains source manifests for Linux and Windows and a separate qualification record for the Windows cleanup update. [Linux manifest](../research/project-v359-linux/SOURCE-PROOF.json) · [Windows manifest](../research/project-v359-windows/SOURCE-PROOF.json) · [Windows cleanup record](WINDOWS-CLEANUP-v355.md)

## Research edition — English + Русский

**[Read the full report](research/REPORT.en.md)** · **[Полная русская версия](research/REPORT.ru.md)**

[Archived HTML in English](../site/research/en/index.html) · [Архивный HTML на русском](../site/research/ru/index.html) · [English PDF](../site/research/downloads/sky-research.en.pdf) · [PDF на русском](../site/research/downloads/sky-research.ru.pdf)

Fourteen chapters cover tasks, matched conditions, accounting, quality, token mechanisms, historical experiments, platform failures and validity limits. Both languages use the same [accepted aggregate dataset](../research/evidence.json).

The historical **v359** controlled engineering cohort has **24 authored Python tasks**, 192 executions and 96 pairs, comparing Sky with mini-SWE-agent using Luna and DeepSeek on Windows and Linux hosts. Both agents receive identical public files and read them independently, without source preload.

| Host / model | Sky logical tokens | mini logical tokens | Sky / mini ratio [pointwise 95% CI] | Functional Sky / mini | Strict Sky / mini |
| --- | ---: | ---: | --- | --- | --- |
| Windows / Luna | 309,713 | 449,152 | 0.690× [0.539–0.856] | 24/24 · 24/24 | 24/24 · 24/24 |
| Windows / DeepSeek | 483,398 | 1,352,492 | 0.357× [0.246–0.514] | 24/24 · 24/24 | 24/24 · 22/24 |
| Linux / Luna | 227,103 | 434,387 | 0.523× [0.456–0.606] | 24/24 · 24/24 | 24/24 · 23/24 |
| Linux / DeepSeek | 395,883 | 1,058,090 | 0.374× [0.314–0.448] | 24/24 · 24/24 | 24/24 · 22/24 |

The parent in this study was deterministic and used no model tokens. The five strict failures were file-scope violations. Each row repeats the same 24 tasks. The design cannot isolate the effect of the host operating system. The intervals use 20,000 task-cluster bootstrap draws with seed 359332.

[Historical lineage](../site/research/en/lineage.html) · [Beta.2 integration record](CLOSED-BETA.md) · [Native build provenance](RESEARCH-NATIVE-v351.ru.md) · [Original snapshots](RESEARCH-BUILD-v348.ru.md)

## Other research cohorts

- v359: 24 authored engineering tasks, 192 main executions, 96 pairs; fully audited logical accounting, zero unknown usage; all functional checks pass, strict Sky 96/96 and mini 91/96. Not a clean external holdout.
- Linux function 400: complete accounting and quality; Luna token reduction unconfirmed by its interval; DeepSeek has lower tokens with a quality tradeoff.
- Windows function 400: complete accounting, two original unobserved quality outcomes; later diagnostic grades do not replace them.
- Additional function repeats: 800 per host, all quality outcomes observed; one unknown-usage attempt per host, all-attempt totals null.
- Native worker v332–v345: 2,113 closed pairs out of 2,400 planned, 200 task identities, operational unknown 13; historical partial study, not the v359 runtime.
- Historical official SWE-bench Multilingual evaluator sample: five qualified cases, zero agent model results on those issues. Later beta.2 Go/JavaScript/Rust real-repository integration is a separate acceptance record, not paired research or a SWE-bench score.
- Recovered archives: six campaigns dated 8–16 October 2026; original file counts and selected preservation hashes, no fresh full raw/usage re-audit or current-beta performance claim. [Inventory](../research/historical-index.json).

## Rebuild the November edition

Run `python3 research/build.py` from the repository root. It uses only the standard library and builds both languages from shared aggregates and authored bilingual text. To rebuild PDF editions, use `python3 research/render_pdf.py` in an environment with ReportLab. The local HTML edition needs no JavaScript or build service.

The analysis and raw audit were performed before this presentation build. Regenerating pages does not rerun agents or graders. [Aggregate data](../research/evidence.json) · [Results table](../site/research/downloads/results.csv)

The v359 measurements belong to their historical platform snapshots. Beta.2 subsequently unified the sources and recorded its own repository-integration results.

A ratio of 0.690× means Sky used about 31% fewer logical tokens than mini. Host-specific estimates do not establish an operating-system effect. Experiment IDs, source snapshot IDs and semantic release tags are distinct.

The archive inventory is available as [JSON](../research/historical-index.json) and [CSV](../site/research/downloads/historical-index.csv). Keep its counts separate from the matched experiment.
