# Skybench · Sky v5 Beta over SSH

14 December 2026 · Build 5.0.2 · [Русский](RESEARCH.ru.md) · [Aggregate data](../research/skybench-v5.json) · [Previous studies](RESEARCH-ARCHIVE.md)

**What changed after v5 build 5.0.1 was withdrawn?** In the repeat, the parent made 147 model calls, down from 190. Estimated cost per accepted solution fell from $0.054201 to $0.033719. The repeat passed 44 of 49 runs. Sky 4.9.2 passed 47, and both Codex profiles passed all 49.

The two corrected v5 series used the same binaries. Neither established savings at equal quality against 4.9.2. The first matched the pass count but lacked usage for a worker call. The repeat had complete input and output counts but missed the 47-pass threshold. Sky v5 ships as a beta for the SSH workflow.

## Results

Each series covers 19 tasks with repeats, giving 49 graded runs. The prices below include rejected results and retries. Divide the entire series cost by its number of accepted solutions. A dagger marks estimates with one unmetered call.

| Series | Accepted | Metered / calls | Total | Per accepted | Median (s) |
| --- | ---: | ---: | ---: | ---: | ---: |
| v5 SSH · first | 47/49 | 312/313 | $1.748377† | $0.037200† | 42.5 |
| v5 SSH · repeat | 44/49 | 304/304 | $1.483625 | $0.033719 | 41.7 |
| 4.9.2 · local | 47/49 | 306/306 | $1.787006 | $0.038021 | 40.8 |
| Codex Clean | 49/49 | 222/222 | $4.478498 | $0.091398 | 29.8 |
| Codex Bloated | 49/49 | 217/217 | $4.937907 | $0.100774 | 30.3 |
| v5 SSH · withdrawn | 45/49 | 354/354 | $2.439023 | $0.054201 | 52.2 |

The first corrected v5 series needed 50 attempts. A worker stream timed out (HTTP 499) and a retry completed. Only 312 of 313 calls returned usage. With the stated cache assumptions, the first price is a lower bound. Across the two series the result was **91/98**, at least **$3.232002** in total. Both measurements appear separately above.

The 4.9.2 comparison uses all 49 runs on a working setup. Four extra infrastructure attempts failed during port forwarding or local checks. Including them raises the observed total to $2.066349 across 53 attempts, with one missing usage record. Both versions of this baseline are in the JSON.

## Where the money went

| Series | Astra calls | Astra cost | Luna calls | Luna cost |
| --- | ---: | ---: | ---: | ---: |
| v5 SSH · first | 152 | $1.702136 | 161 | $0.046241† |
| v5 SSH · repeat | 147 | $1.444174 | 157 | $0.039451 |
| 4.9.2 · local | 147 | $1.734461 | 159 | $0.052545 |
| v5 SSH · withdrawn | 190 | $2.385406 | 164 | $0.053617 |

The withdrawn build spent $0.65202 more than 4.9.2. Parent calls accounted for $0.65095 of that difference. The fix lets the parent use the final delegation receipt directly and avoids repeating task text in worker instructions. A client that has a terminal receipt can review the candidate immediately. After a disconnect, recover by the original target and request ID.

- **Against 4.9.2** the repeat cost 11.32% less per accepted solution. A paired 95% bootstrap interval for savings ran from −4.72% to +25.40%. Both higher and lower costs are plausible.
- **Against Codex** the same repeat cost 63.11% less per accepted solution than Clean and 66.54% less than Bloated. Those controls passed five more runs. They were recorded earlier on the same task set, without a new simultaneous run.
- **Cache sensitivity** matters. Pricing the same token counts at fresh-input rates makes v5 **7.08% more expensive** per accepted solution than 4.9.2. This calculation changes prices only.
- **Quality** varied across tasks. Both versions passed 42 of the same runs, only v5 passed two and only 4.9.2 passed five. All five v5 misses passed public checks and failed hidden checks. Three involved research and two involved 3D work. A successful worker receipt still needs review.

## How to read the comparison

Codex CLI 0.177.4 used Astra 6.3 at high effort as the parent or solo agent. Clean used a minimal profile. Bloated included additional instructions and skills. Sky delegated to Luna 6 at high effort. The controls and 4.9.2 ran on a Mac. For 4.9.2, 40 runs used the native sandbox and nine used Podman. Sky v5 used a Mac controller and a Linux x64 runner over SSH with Docker. The protocol, isolation and execution host changed together, so this study cannot isolate the cost of SSH.

The final files were checked in the same Linux environment on fresh copies. Acceptance required a completed turn, adherence to the protocol and file scope, and passing public and hidden checks. Sky receipts and delivered artifacts were cross-checked. Median time includes the parent, worker and retries, excluding setup, gaps between attempts and external grading.

The interval uses 20,000 paired draws of 19 tasks with replacement (seed 20261214). All repeats of a task stay together. For the interval, unresolved cache reads in the 4.9.2 baseline receive the cheaper cached rate. The point estimate uses the main pricing rule below. The 49 runs are repeated measurements on a small bank.

### Pricing

Fixed study rates in USD per million tokens. These estimates exclude subscription charges, machines and human review.

| Model | Fresh input | Cache read | Output | 30 min write |
| --- | ---: | ---: | ---: | ---: |
| Astra 6.3 high | 8 | 0.4 | 40 | 10 |
| Luna 6 high | 0.1 | 0.01 | 0.5 | 0.125 |

Count input only once. Subtract reported cache reads and writes from input, then price the remainder at the fresh rate. Missing read counts are priced as fresh. No separate write fee is added without a reported write. Output includes reasoning. A missing request total remains unknown. In the JSON, `unknown_read` counts input tokens with unknown cache status, `unspecified_write` counts calls without a write counter and `missing` counts calls without usage. `no_cache` reprices all input at the fresh rate.

## Check the numbers

Run this from the repository root with Python 3. No provider access is needed.

```sh
python3 -B research/verify_skybench_v5.py
```

The [verifier](../research/verify_skybench_v5.py) recomputes role costs, totals and per-pass comparisons from [aggregate counters](../research/skybench-v5.json). It cannot rerun private tasks, grade individual outputs or reconstruct the bootstrap interval. Prompts, profiles, model traces, hidden tests and reference answers stay private.

The [study build](https://github.com/teo-nex/Sky/commit/ebac4cb99e775cd3b0e8107d2581bfc68548626c) and [released build](https://github.com/teo-nex/Sky/commit/0c93cf231f3f9b6d0eb8b1de98b5b397acb8bcf4) share runtime sources. Packaging changed the version and documentation. [Release qualification](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.5.0.2/QUALIFICATION.json) covers the archives and a separate live SSH task. [Installation and platform limits](PLATFORMS.md) · [4.x and earlier studies](RESEARCH-ARCHIVE.md)
