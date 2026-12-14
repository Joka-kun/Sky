# Sky Rust-port optimization roadmap

> Historical planning notes from the second optimization wave. The remaining items and measurements describe the Rust port at that point. For Sky v5 Beta see [platform qualification](docs/PLATFORMS.md) and [Skybench results](docs/RESEARCH.md).

## 1. Where we are (measured, not estimated)

Linux, strict harness, zero validation errors across all matrices:

| metric | preperf | after wave 1 (main agent) | after wave 2 (GPT) |
|---|---:|---:|---:|
| large-c1 total | 12,999 ms | ~4,200–4,466 ms min | ~5,023 ms min (big disk) / −6.9% vs wave 1 same-disk |
| large-c3 total | 19,560 ms | ~5,839–6,085 ms | ~6,646 ms min (big disk) / −10.9% vs wave 1 same-disk |
| binary size | — | 6.41 MB | 4.65 MB (fat LTO + strip) |
| e2e standalone_mcp | 48.7 s | 3.0 s | green |
| dependencies | 11 direct / 166 lock | 3 direct / 15 lock | unchanged |

Cross-disk cumulative numbers are not comparable (tmpfs vs vda); use same-disk deltas only. macOS measurement (GPT, temp copy): **native Python 3.8 s vs Rust 7.2 s on the same 31 MB / 601-file task** — the Rust port is still ~1.9× slower than the Python implementation it replaces on the core task, while winning startup/MCP paths by ~90×.

## 2. North star: close the macOS core-task gap

The single most important open fact. The Linux verification pass elimination does not explain a 2× task-time gap on Mac. Hypotheses to attack in order of likelihood — each needs measurement on Mac, not Linux extrapolation:

1. **APFS clonefile not used or not hitting.** Check-copy isolation pays full copies on every check if the reflink path misses APFS clonefile. Python's tar-to-container model may simply be cheaper on APFS semantics. Measure per-check copy cost on Mac first; if clonefile is unused, wire it (copyfile with COPYFILE_CLONE) behind the same fallback discipline as Linux FICLONE.
2. **macOS verification syscall cost.** The secure-traversal openat chains, per-file root re-verification and fstat gates are priced on Linux tmpfs; on APFS/BridgeOS the syscall pricing differs materially. Profile with instruments/dtrace equivalent or timing instrumentation before optimizing blind.
3. **f_bsize build fix is a blocker for any mac measurement** (see §5). Land it first — currently the mac build only exists as a temp patch.

Deliverable shape: a Mac-run matrix with the same harness semantics (minimums, not medians), then attack whatever dominates — do not port Linux assumptions.

## 3. Tier 1 — proven-safe, ready to implement

These have exact proof arguments already established in the two waves; they are implementation work, not research.

1. **copy_file_range bounded fallback** for non-reflink filesystems (Linux ext4 covers most real users). Copy fallback measured ~87 ms/500 files on tmpfs; target 0–40 ms/check. Constraints: correct partial-copy fallback, unchanged source reopen/metadata checks, digest path retained for pinned inputs, fresh tree per row.
2. **Exit-aware wait** for short checks and runner shutdown: 0–20 ms/check, 0–50 ms at shutdown, provided cancellation/deadline/output-monitoring cadence is unchanged.
3. **SSE line borrowing**: borrow complete lines, buffer only split lines. Negligible in fixture but free; byte-identical BOM/CRLF/bounds/poison/truncation behavior required.
4. **Revision cache borrowed lookup** ("digest matches" probe without allocation on equality-only hits). Lock/shard savings are unmeasured — profile revision.rs:246–289,621–653 and workspace.rs:79–110 before adding sharding or a thread pool.

## 4. Tier 2 — needs proof or measurement first

Each item names its exact missing proof. Do not implement without closing it.

1. **openat2(RESOLVE_NO_SYMLINKS) root resolution** (potentially 100–300 ms/large run — the biggest single measured-shaped remaining item). Missing proof: the existing chain requires *read* access on each ancestor; a kernel pathname walk requires only *search* access. That is a genuine admission widening, not a theoretical one. Either prove per-deployment equivalence (workspace roots are operator-owned trees where the difference is void) with an explicit admission argument, or keep the chain. Owner agrees with the caution; deferred by both agents.
2. **Final-delivery settled-fingerprint reuse** (up to ~60 MiB of rereads per large delivery, 50–150 ms target). Keep all three checkpoints and both namespace walks; reuse only after fresh rooted identity/mode/size check with the same leaf and root fences; full equality path for fresh files/unsupported filesystems/mismatches. Missing: the per-checkpoint window proof written down and tested with mutation probes, not just argued.
3. **Startup envelope/scan separation** (~30–90 ms): typed authority-validation supplies budgets to the in-memory gate while State::open retains the live-snapshot pair. Missing: proof that no workspace bytes from the earlier validation are consumed before the snapshot pair; preserve deadline start, error ordering, digest/policy checks.
4. **model_loop committed-prefix caching**: cache committed length, index only admitted pages; must prove identical budget boundaries across correction, resume and parent review. Full-history HTTP payloads still scale with sum of transmitted prefixes — a separate, larger cost that this does not fix.
5. **OCI archive reuse across checks.** Currently USTAR rebuilt + multiple CLI spawns per check; host matrix puts no bound on these costs. Missing: fresh namespace and mode evidence — the content-only revision does not supply it. Needs either a metadata-carrying revision extension (deep) or a per-check archive-diff proof.
6. **MCP shutdown-after-EOF job cancellation**: server waits for `waiting` jobs after client disconnect, potentially to 600 s. Check Python parity first; if Python cancels, this is a regression fix not an optimization.

## 5. Platform gates (publication blockers, not optional)

1. **macOS build**: `f_frsize` does not exist in the macOS libc statvfs; use `f_bsize` in `mcp_server.rs`/`util.rs` (currently only a temp patch in GPT's measurement copy). Land properly with a cfg or a portable helper.
2. **macOS Seatbelt runtime verification** — never run; Linux host cannot do it.
3. **Windows**: compile impossible on this host (no target, offline). The `forbid(unsafe_code)` vs Win FFI architecture was fixed in source (winffi module in lib) but never compile-verified. CI gate required.
4. **Podman runtime** — podman absent on the verification host; Docker-only evidence.

## 6. Rejected — do not retry without new evidence

1. **Structural dedup of the 5× workspace_revision calls.** Post-check vs capture-initial guard overlapping but distinct windows (a model turn sits between them); the startup call guards the pre-model window. Removing any requires a formal window-coverage proof; capture() initial-vs-post-check reuse was analyzed and rejected because captured bytes must bind to a revision proven at capture time. Estimated ceiling ~400–500 ms/run, not worth the proof risk.
2. **Batch endpoint checks replacing per-file root verification.** Per-file checkpoints are load-bearing: endpoint-only checks cannot prove the visible root stayed bound during an individual read.
3. **Byte-comparison removal anywhere hash equality exists.** Full byte equality in FileSnapshot comparisons is deliberate defense-in-depth; hash equality is the content proof, byte equality is the cheap additional check while bytes are already in memory. Both waves preserved this.
4. **RLIMIT-based output caps** — Python parity is polling-based; divergence would be a behavior change requiring owner decision, not an optimization.

## 7. Measurement hygiene (hard-won, keep)

- Compare harness runs by **minimum**, never median: medians moved ±15% with background load while large-c1 minima reproduced at 4203/4207 ms across independent runs.
- tmpfs /tmp needs **≥ 5 GiB free or installer preflight fails** — target dirs and test residue eat it; two MCP tests fail environmentally otherwise. Use a big-disk TMPDIR for test suites.
- Isolate variables: one patch per measurement; separate target dirs per LTO variant; the stored matrices never isolated LTO's runtime effect (binary size reduction is certain, runtime effect unmeasured).
- Host-check matrices measure no OCI and no `--apply` path — both need their own fixtures before claims.
- Harness: `python3 sky_perf_harness.py benchmark --skip-build --sizes large --checks 1 3 --repetitions 5 --target-dir "$TARGET"`. strace is unavailable on the Linux box despite the harness flag — measure syscall work indirectly by latency.

## 8. Integration state

- Main line: `/tmp/sky-pr22-review` @ `8c41374` (includes string/comment-aware TOML audit fix).
- GPT wave: `/tmp/opencode/sky-gpt-findings` @ `1459a83` — independent verification accepted (proof review clean; they additionally closed a public-input pin gap in the wave-1 metadata-first path).
- Integrated: `/tmp/opencode/sky-integrated` @ merge `15acdd0` on `8c41374`, lib 373 + bin 94 green.
- Before any push: scrub all commit authors; final HEAD verification must use `1459a83`/`15acdd0`, not intermediate progress-report hashes (history was rewritten mid-wave once).
