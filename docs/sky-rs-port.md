# Standalone Rust client

For a local project, start with [installation](#build-and-install) and [setup](#configure-a-check-engine-and-model). For a Linux project on a server, follow the [SSH walkthrough](#try-the-ssh-workflow). [Пошаговая установка](QUICKSTART.ru.md) · [Platform support](PLATFORMS.md)

`sky-rs` is the user-facing binary in the standalone Sky beta. Install it into a **new** prefix. It contains the launcher, worker, provider adapters, checks and MCP server. No bundled Python, `sky.py`, or separate Sky core executable is required. Python is a project dependency only when a selected check uses it. Do not install this binary over a packaged beta installation or point its uninstaller at one.

## SSH and model access

[Remote setup guide (RU)](SKY-5-REMOTE.ru.md) covers a controller on macOS and a Linux runner. Install the same build at both ends. Register the server policy with `target-add`, inspect it with `remote-check` and generate a dedicated MCP entry with `remote-config`. Use `--controller` when model access stays on the Mac. Omit it for server-side credentials. In the latter mode, the Mac only needs `install`.

For ChatGPT or Google Cloud Vertex AI, `login --provider chatgpt --headless` or `login --provider google --headless` prints a browser URL and an SSH tunnel command. Use the tunnel from the browser machine. Google requires a Desktop OAuth client and a Vertex AI project. The beta qualification covers offline responses and the callback flow. Live user consent and a live OMP subscription login remain unverified.

### Try the SSH workflow

Use separate installations for this example. Download and [verify the matching archives](#build-and-install) on both hosts. Run each install command from the extracted directory. Choose a trusted server and a dedicated account. The model may see selected file contents. A controller can spend model quota on requests from its runner.

**On Linux x64** set `MODEL` to the same worker route as on the Mac and `IMAGE` to a local Docker image with Python 3 pinned as `repository@sha256:…`. Start with a new test project. Stop if a command fails.

```sh
mkdir "$HOME/parser-test" &&
  printf '%s\n' 'def parse(text): return text' > "$HOME/parser-test/parser.py" &&
  printf '%s\n' 'from parser import parse' 'assert parse(" 42 ") == 42' > "$HOME/parser-test/check.py"
```

```sh
./sky-rs install --prefix "$HOME/sky5" --configure \
  --engine docker --image "$IMAGE" --provider controller --model "$MODEL"
SKY="$HOME/sky5/bin/sky-rs"
"$SKY" doctor
"$SKY" agent-init --scoped --project "$HOME/parser-test" \
  --write parser.py --check-input check.py --check 'python3 -B check.py' \
  --return-file parser.py --max-jobs 12
```

Record `policy_sha256` and the absolute installation path. `requires_ssh_controller` in the doctor's output is expected in this mode. The server pins the project, permissions and checks. Container checks have no network access. Use fixtures for services such as databases.

**On the Mac** set `PIN` to that hash. Replace `linux-dev` with an OpenSSH alias with a verified host key and noninteractive access. Replace `/home/dev/sky5` with the server installation path. This example uses a local OmniRoute gateway. Set `MODEL` to the worker route and make `OMNIROUTE_API_KEY` available privately to Sky and its MCP process.

```sh
./sky-rs install --prefix "$HOME/sky5" --configure --provider omniroute --model "$MODEL"
SKY="$HOME/sky5/bin/sky-rs"
"$SKY" doctor
"$SKY" target-add --target parser --host linux-dev --remote-base /home/dev/sky5 \
  --policy-sha256 "$PIN" --controller
"$SKY" remote-check --target parser
"$SKY" remote-config --target parser --codex
```

`remote-check` checks the connection, mode, policy and 5 GiB free-space threshold without calling a model. After it passes, copy the printed TOML into Codex. Omit `--codex` for JSON clients such as Antigravity. Repeat `--target NAME` to expose additional registered targets. Restart the MCP client after changing the list.

Call `sky_delegate` on `sky_remote` with these arguments. Use a fresh request ID for each new task.

```json
{"target":"parser","request_id":"parse-001","task":"Make parse strip whitespace and return an integer."}
```

On `SUCCEEDED`, inspect the returned `verified_artifact` or open the candidate on the runner. The project stays unchanged. After a lost response, use `sky_status` and `sky_result` with the same `target` and `request_id`. To cancel, use `sky_cancel` with that pair. Each target handles one task at a time. [Cost and quality on Skybench](RESEARCH.md)

## Build and install

Download the archive for your OS and the separate `SHA256SUMS` from the public release. The table gives the checksum command for each archive. Match its SHA-256 to the line with the exact archive name before extracting it. Run the install commands below from the extracted directory. Allow at least 5 GiB of free space on the installation volume for runs. [v5 Beta downloads](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.5.0.3) · [Latest release](https://github.com/teo-nex/Sky/releases/latest)

| Platform | Check the downloaded archive |
| --- | --- |
| macOS Apple Silicon | `shasum -a 256 sky-native-0.1.0-beta.5.0.3-macos-arm64.tar.gz` |
| Windows x64, PowerShell | `Get-FileHash -Algorithm SHA256 .\sky-native-0.1.0-beta.5.0.3-windows-x86_64.tar.gz` |
| Linux x64 | `sha256sum sky-native-0.1.0-beta.5.0.3-linux-x86_64.tar.gz` |

On macOS or Linux, install and check the receipt in the same shell.

```sh
SKY="$HOME/.sky-native-5.0.3/bin/sky-rs"
./sky-rs install --prefix "$HOME/.sky-native-5.0.3" && "$SKY" verify
```

In Windows PowerShell, keep this session open for setup.

```powershell
$prefix = Join-Path $env:USERPROFILE '.sky-native-5.0.3'
$sky = Join-Path $prefix 'bin\sky-rs.exe'
.\sky-rs.exe install --prefix $prefix
if ($LASTEXITCODE -eq 0) { & $sky verify }
```

To build from source, use a current stable Rust toolchain:

```sh
cargo build --release --locked --manifest-path crates/sky/Cargo.toml --features standalone-client --bin sky-rs
crates/sky/target/release/sky-rs install --prefix "$HOME/.sky-native"
SKY="$HOME/.sky-native/bin/sky-rs"
"$SKY" verify
```

The separate release `SHA256SUMS` covers the download archive. Inside the extracted archive a second `SHA256SUMS` covers the executable. If you also pass `install --sha256 DIGEST`, use the executable's digest. After installation, `verify` checks the files against the local installation receipt.

When upgrading, use a fresh prefix and run `setup` there. If `agent-config --codex` reports `Existing Sky registration differs; merge manually`, run `agent-config` from the new installation. Update the existing `[mcp_servers.sky]` entry using the returned `codex_toml`, then repeat registration and open a fresh client session. Both `command` and the `--base` argument should point to the new installation.

## Configure a check engine and model

On macOS, for example:

```sh
"$SKY" setup --native-sandbox --chatgpt --reasoning-effort medium
"$SKY" doctor
"$SKY" agent-config              # Print MCP settings without modifying a client
```

New ChatGPT installations select `gpt-6-luna` when listed, then `gpt-6.1-terra`. To select Sol or another listed model, pass its exact name with `--model`. Existing installations keep their configured model. ChatGPT setup opens the browser if no session exists and checks the requested model against the account's catalog. `chatgpt-login`, `chatgpt-models` and `chatgpt-logout` manage the same installation-local session. Doctor checks catalog membership without generating a completion. For an API-key installation, `doctor --check-model` does send one completion and can consume quota. The worker receives a per-run token, not the gateway key or OAuth access token.

On Linux or Windows, start a local Linux container engine and confirm that `docker info` shows the server. With Docker, the following ChatGPT examples use a pinned Python 3.13 image for standard-library checks. Choose an image with your project's dependencies if its checks use other tools.

```sh
# Linux
IMAGE='docker.io/library/python@sha256:e123d49d13f666b842ae2b925bf30703910481c67c89edc0a6b42e09d2b2168d'
"$SKY" setup --engine docker --image "$IMAGE" --pull-image --chatgpt && "$SKY" doctor
```

```powershell
# Windows, in the user's Docker Desktop session
$image = 'docker.io/library/python@sha256:e123d49d13f666b842ae2b925bf30703910481c67c89edc0a6b42e09d2b2168d'
docker image inspect $image *> $null
if ($LASTEXITCODE -ne 0) {
    docker pull $image
    if ($LASTEXITCODE -ne 0) { throw 'Image pull failed. Check Docker Desktop and retry.' }
}
& $sky setup --engine docker --image $image --chatgpt
if ($LASTEXITCODE -eq 0) { & $sky doctor }
```

On Linux you can also use Podman, or connect the worker to an API provider. Supply a local socket when the engine requires it and an immutable Linux toolchain image without declared volumes. Include `/usr/bin/timeout`, `/bin/sh`, `tar` and the tools needed by the checks. For an API provider with Docker, set the three variables below to the image, provider URL and model, and export your key as `SKY_API_KEY` in the environment that will launch Sky.

```sh
"$SKY" setup --engine docker --image "$PINNED_IMAGE" --pull-image \
  --provider custom --base-url "$PROVIDER_URL" --key-env SKY_API_KEY --model "$MODEL"
"$SKY" doctor
```

`PINNED_IMAGE` must be `repository@sha256:<digest>` to pull; an already installed `sha256:<image-id>` works without `--pull-image`. Podman and macOS container users must also pass `--engine-endpoint unix:///absolute/path/to/socket`. Windows uses the Docker Desktop Linux engine pipe. Runtime checks use a disposable container and a streamed workspace archive, not a host bind mount. Networked `prepare-image` and privileged `prepare-engine --install-engine` are separate **operator-only** actions; neither runs on behalf of the worker. `--engine host` is not a sandbox: use it explicitly only for trusted checks.

On Windows, pull the pinned image in a PowerShell session that has access to Docker Desktop. Once `docker image inspect` finds it, pass the same image reference to `setup --engine docker --image … --chatgpt`. This also works for remote sessions where Docker's credential helper cannot open the interactive user's registry credentials.

### Antigravity CLI worker (experimental)

On Apple Silicon, install the official CLI separately, sign in with `agy` and disable **Use AI Credits** in its settings. In a separate Sky installation, choose a model listed by `agy models` for your account.

```sh
"$SKY" setup --native-sandbox --provider antigravity --agy-bin "$(command -v agy)" --model gemini-4-carbon-high
"$SKY" doctor
```

Use the full ID or select a level with `--effort`. MCP checks the final model ID against the allowed models after applying `reasoning_effort`. A different model reported by the CLI fails the task. Sky checks the CLI binary hash and requires `"useG1Credits": false`. The CLI runs with your user privileges. Use a dedicated account and review the candidate manually. This mode does not support `--apply`. See the [setup and test guide](ANTIGRAVITY-TEST.ru.md) for limits and examples.

## Verifying that a check image has the tools a project needs

`prepare-image` knows nothing about `policy.checks`: a policy belongs to a project and is created separately. A run therefore discovers a missing tool only through its pre-flight probe, after the task has been admitted. For a large project that can mean rebuilding an image, or fixing the engine marker, per attempt.

`verify-image` closes that gap as a separate operator action:

```sh
"$SKY" verify-image --image sky-project:beta2 \
  --check "cargo test --offline" --check "npm test"
```

It resolves each declared command's `argv[0]` inside one restricted container, using the same probe a run performs, so a passing result matches what the run will observe. It does not execute the acceptance commands themselves.

Exit status and the final JSON line:

- `0` with `"ok":true`, `checked` and `executables` — every tool is present.
- `1` with `"error":"CHECK_EXECUTABLE_MISSING"`, `check_id`, `executable`, `affected_checks` and `next_step` — the image lacks a tool. `affected_checks` lists every declared check that resolves to the same executable, so a multi-check policy is diagnosed in one pass.
- `2` for usage or image-resolution errors.

`--image` accepts a tag (`sky-project:beta2`) or a full `sha256:<id>`. A tag is resolved through the local engine first, so the report and the probe always refer to the same image.

## Output budget and `OUTPUT_LIMIT`

`max_output_tokens` is the ceiling for a **single model response**, and a reasoning model charges its thinking against that same budget. The default is 12000, which is enough for a small edit and not enough for a task that has to emit a large file.

When a provider returns `finish_reason: length` and the worker ran no tools on that turn, Sky can ask it to continue with a shorter tool call. This shares a pool of up to two corrections with invalid tool-call turns and counts toward the turn and context budgets. Read the terminal receipt to learn whether the whole run failed. Inspect the event stream for the truncated response.

```sh
"$SKY" watch --follow
```

In `events.jsonl`, compare the response's reported output with the configured ceiling. Reasoning tokens count toward that ceiling. Their share varies by response. A missing provider counter is unknown.

Raise it at installation time, or change it later on the existing installation
without rebuilding anything:

```sh
"$SKY" config --max-output-tokens 32000
```

`setup` is deliberately one-shot, so this command exists for the case where the
installation is already in service. It changes only the output budget and
leaves the model, engine, image and key untouched.

Or at installation time:

```sh
"$SKY" setup ... --max-output-tokens 40000
```

Accepted range is 1-64000. The value is validated before the installation is written, and the ceiling is enforced in one place (`MAX_OUTPUT_TOKENS_CEILING`) so the config parser and the model catalog cannot disagree.

The default deliberately stays at 12000: raising it changes what a run is allowed to spend, so it is an explicit operator decision rather than a silent change.

## Reading binary inputs

For a read-only input containing a NUL byte or invalid UTF-8, the worker's `code_read` displays hexadecimal bytes with their offsets. Each numbered row covers up to 16 bytes. Use `start` and `end` for a row range, or follow `next` for another page. Each binary page contains at most 1,024 display characters.

## ChatGPT cache diagnostics

With ChatGPT sign-in, read the run's `events.jsonl`. Each `responses_prefix` event reports the matching leading input items and their serialized size compared with the preceding request. Each `responses_usage` records the token counts the provider returned. Only the provider's cached-input count measures a cache hit. Compare the first and subsequent turns separately, and record the worker model and provider. In 4.8.7, `model_unchanged` in the prefix event identifies whether the model stayed the same. A change of model excludes model-specific response IDs and encrypted reasoning from local replay. Budget the first call to the new model at its uncached input rate until its receipt reports a hit. An absent count is unknown. The direct Responses adapter uses automatic cache routing by default. An operator can supply `SKY_PROMPT_CACHE_KEY` to group requests explicitly. Prefix diagnostics contain counts and flags and omit message bodies and key values.

For a ChatGPT worker with a stable prefix and at least 1,024 previously reported input tokens, two consecutive reported zero reads trigger a bounded recovery attempt if the server provided a turn-routing token. Sky echoes that token on the next ordinary tool round trips. Two further consecutive misses suppress the attempt for the rest of that user turn. A new task, model or credential resets routing state. No additional inference requests are made. `turn_state_sent` and `turn_state_available` are booleans. Use `previous_input_is_prefix` to distinguish a changed request from a provider miss on a reusable prefix.

Per-run receipts include reported cache writes and their 30-minute and 12-hour breakdown when available. `known_tokens` can recover usage from the event stream after an interrupted worker. A missing counter stays unknown. Input includes cached tokens. For the cost of a delegated task, add the parent client's usage at its own model rates. [Разбор квитанции и стоимости](RUN-DIAGNOSTICS.ru.md)

## Task and MCP commands

### Delegate a task through MCP

Codex registration also sets a 120-second default for Code Mode `exec` calls when the target profile enables `code_mode` or `code_mode_only` and has no explicit wait. This affects all Code Mode cells in that profile. It does not enable Code Mode. Explicit cell directives still win. The setting is read by a new Codex process, including an inner app-server that loads this profile. An independent client with its own configuration controls its own timer. Uninstall removes an unchanged Sky-managed default.

After `doctor` succeeds, run `agent-config --codex` and open your project in a new Codex session. For another stdio MCP client, run `agent-config` and copy the returned `mcp.command`, `mcp.args` and applicable environment and timeout settings. This shared registration serves the project named in each request.

The following example shows the **arguments** for the `sky_delegate` tool. Replace the project path with an absolute path on the machine running Sky. The example assumes both named Python files already exist at the project root and the check engine provides Python 3.

```json
{
  "project": "/absolute/path/to/project",
  "request_id": "empty-search-1",
  "task": "Fix the handling of an empty filter in search.py.",
  "write": ["search.py"],
  "check_inputs": ["test_search.py"],
  "checks": ["python3 -B -m unittest test_search"]
}
```

| Argument | What the worker receives |
| --- | --- |
| `project`, `request_id`, `task` | Absolute project directory, an ID of 1–64 ASCII letters, digits, underscores or hyphens, and a nonblank task of up to 1,000 Unicode characters. Put longer instructions in a selected input file. |
| `read`, `check_inputs` | Exact project-relative paths to existing read-only files. Include imports and fixtures the check needs. Use `check_inputs` for files the checks depend on. |
| `write`, `create` | Existing files the worker may edit and new files it may create. Declare 1–64 writable paths in total. For a new file in a subdirectory, select an existing input in that directory or one of its descendants. |
| `checks` | One to sixteen commands to run in the configured check environment. |
| `return_file` | Optional path from `write` or `create`. A successful receipt can include up to 4,096 bytes of verified UTF-8 content inline. |

Session delegation snapshots only selected files. Its working set is bounded at 2,048 files, 4 MiB per file and 32 MiB total. The worker context has a separate default ceiling of 192,000 bytes. For a CLI job that should also snapshot just the declared files, pass `run --scoped`. [Worker context and model grants](#other-native-commands)

Wait for the `sky_delegate` reply. With `state: SUCCEEDED`, inspect the files in the directory named by `candidate` and review the check results. MCP leaves the source project untouched. Windows requires manual transfer after review.

If the client disconnects after the native worker started, reconnect to the same installation. Call `sky_result` with the original project and ID, for example `{"project":"/absolute/path/to/project","request_id":"empty-search-1"}`. The worker can finish and save its receipt after disconnection. The full `sky_result` reply exposes the current `state` and a `final` record when available. After `SUCCEEDED`, read `final.result.candidate` and `final.result.checks`. `sky_status` reports state and `sky_cancel` requests cancellation. Use a new ID when changing the task, scope or checks. Starting another delegation with a new ID can spend a second worker budget.

### Other native commands

For a short text deliverable, set `--return-file PATH` on `agent-init` or pass `return_file` to `sky_delegate`. The path must be in the job's exact write or create scope. After successful verification the terminal reply includes `verified_artifact` with the path, byte count, SHA-256 and UTF-8 `untrusted_content`. Clients can display it without a second read. Binary files, missing files and content over 4096 bytes use the standard candidate receipt. Treat artifact text as project data.

For Docker and Podman, Sky checks that each required check command exists in the pinned image before calling the worker model. If the receipt reports `CHECK_EXECUTABLE_MISSING`, use `check_id` and `executable` to identify the check. Choose an equivalent command supplied by the image, or configure an image containing the required tool and rerun. For a check such as `sh -c ...`, Sky can confirm the shell up front. Commands inside the script run during verification. If the session ends after a check fails, `last_failed_check` can carry its ID and exit code alongside the session error.

- `run --project DIR --task TEXT --write FILE --check COMMAND` returns the verified candidate. `--task-file`, `--task-stdin`, `--scoped` and explicit read/create paths are supported. On macOS and Linux, add `--apply` only if source edits are intended. On Windows, review and transfer the verified candidate yourself.
- `work --prepare` creates a dedicated `Inputs` directory; add `TASK.md` and use `work` to produce a Markdown report. `watch [RUN_ID] [--follow]` reads local run evidence.
- `agent-config --codex` registers the session-scoped MCP server. `agent-init` instead generates a fixed-project policy; `--project-local` or `--codex` also installs project integration files. Use `agent-doctor` / `agent-remove` for the corresponding project or policy. Remove project integrations before uninstalling their prefix.
- `connect --codex --codex-handoff-only` with an explicit project scope installs the read-only plan profile. Reconnect with the project or the policy path and digest. Connection checks use zero model calls.
- Codex integration places the Sky block at the start of the active root instructions, including a nonempty `AGENTS.override.md`. After editing that file, remove the whole block from its opening through closing HTML comment and keep your own changes. Run `agent-remove --project PATH` again to finish removal. Project removal preserves independently issued fixed policies. For older registrations with uncertain policy ownership, the operator can explicitly revoke a leftover policy by digest.
- `serve --session-projects` supports bounded delegation to the active project, using the configured worker model and a default ceiling of 192,000 context bytes. The operator can append `--allow-model NAME` (repeat per permitted model) and `--max-context-bytes N` (1–512,000) to the MCP server launch arguments. Each `sky_delegate` request may select a granted model and a context limit within the ceiling. With no requested limit it receives the smaller of 192,000 and the operator ceiling. `serve --policy PATH --policy-sha256 HASH` launches only native workers. `connect`, `onboard`, and `demo --allow-model-calls` provide fixed-policy setup and a disposable task.
- `benchmark --against codex --codex-home DIR --model NAME --allow-model-calls` runs **two real model-backed arms** and writes `BENCHMARK.json`. It is not part of installation or readiness checks. The author's [core benchmarks](NATIVE-RUST-BENCHMARKS.md) remain development tools, not installation dependencies. The report exposes coverage in `usage.state` and origin in `usage.usage_evidence`. When both arms pass, `sky_minus_codex_tokens` includes each input, output or cached-input delta for which all three participants report that counter on every attempt. A missing output count can leave input and cache deltas intact. The arm receipts retain any partial sums and estimates. The legacy `worker_reasoning_effort` and the explicit `worker_reasoning.configured` both contain the configured worker effort. `worker_reasoning.recorded_request_fields` counts included levels, omitted fields and unknown values across recorded worker requests. With no route receipts this field is `null`. The provider’s actual choice is unknown and appears as `worker_reasoning.provider_selected: null`.
- `uninstall --yes` requires a verified installation receipt. Nonempty run evidence requires explicit `--purge`. On Windows invoke uninstall from the original binary outside the installation.

## Verification boundary

The [stage-one notes](sky-rs-stage1.md) and [recorded benchmark results](../benchmarks/results/pr22-linux-macos.json) describe earlier revisions. They do **not** establish OAuth interoperability, container isolation, performance or parity for this revision. The release notes list the qualification for the downloadable artifacts. Old release archives, research scripts and comparison harnesses are retained; they are not repackaged as native releases.

Historical local optimization measurements are in [sky-rs-optimization-20261129.md](sky-rs-optimization-20261129.md). They cover an earlier candidate’s dependency count, footprint, large-tree A/B, startup and macOS native-task performance.
