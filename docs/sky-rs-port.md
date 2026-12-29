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

**Telemetry is on by default.** Choose **n** at installation or add `--no-telemetry` to `install`. Unattended installs use your saved choice, initially on. After tasks, Sky sends a random installation ID and [usage and error counters](TELEMETRY.md) to nexcoreai.ru in Russia. No code, prompts, file paths or raw logs. Turn it off anytime with `sky-rs telemetry off`.

Download the archive for your OS and the separate `SHA256SUMS` from the public release. The table gives the checksum command for each archive. Match its SHA-256 to the line with the exact archive name before extracting it. Run the install commands below from the extracted directory. Allow at least 5 GiB of free space on the installation volume for runs. [6.0.0 downloads](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.6.0.0) · [Latest release](https://github.com/teo-nex/Sky/releases/latest)

| Platform | Check the downloaded archive |
| --- | --- |
| macOS Apple Silicon | `shasum -a 256 sky-native-0.1.0-beta.6.0.0-macos-arm64.tar.gz` |
| Windows x64, PowerShell | `Get-FileHash -Algorithm SHA256 .\sky-native-0.1.0-beta.6.0.0-windows-x86_64.tar.gz` |
| Linux x64 | `sha256sum sky-native-0.1.0-beta.6.0.0-linux-x86_64.tar.gz` |

On macOS or Linux, install and check the receipt in the same shell.

```sh
SKY="$HOME/.sky-native-6.0.0/bin/sky-rs"
./sky-rs install --prefix "$HOME/.sky-native-6.0.0" && "$SKY" verify
```

In Windows PowerShell, keep this session open for setup.

```powershell
$prefix = Join-Path $env:USERPROFILE '.sky-native-6.0.0'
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

<a id="upgrade-and-rollback"></a>

### Upgrade from 5.0.10

Install 6.0.0 in a new directory. Complete `setup` and `doctor` there. If 5.0.10 is registered in the current Codex profile, use **the new binary** for both commands below. Set the old prefix to the actual directory on your machine. Run the second command only if the first succeeds.

```sh
"$SKY" agent-config --codex --unregister --base "$HOME/.sky-native-5.0.10" &&
  "$SKY" agent-config --codex
```

```powershell
& $sky agent-config --codex --unregister --base (Join-Path $env:USERPROFILE '.sky-native-5.0.10')
if ($LASTEXITCODE -eq 0) { & $sky agent-config --codex }
```

This detaches the matching profile registration and managed hook. Your previous installation, settings and runs remain on disk. Start a fresh Codex session and review the new command in `/hooks`. To roll back, run `agent-config --codex --unregister` using the new installation, then `agent-config --codex` using the previous one.

For an earlier build or a manually edited profile, inspect the existing entry first. If you see `Existing Sky registration differs`, compare the new `agent-config` output with the active profile. Merge only `[mcp_servers.sky]` from `codex_toml`. Check the command and `--base` paths before repeating `agent-config --codex`. Keep unrelated entries and custom hooks intact.

## Configure a check engine and model

On macOS, for example:

```sh
"$SKY" setup --native-sandbox --chatgpt --reasoning-effort medium
"$SKY" doctor
"$SKY" agent-config              # Print MCP settings without modifying a client
```

The worker selection leaves the main agent on its existing model. [Why use Luna 6](../README.md#why-luna-6) · [Cost by role](RESULTS.md)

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

`PINNED_IMAGE` must be `repository@sha256:<digest>` to pull; an already installed `sha256:<image-id>` works without `--pull-image`. Podman and macOS container users must also pass `--engine-endpoint unix:///absolute/path/to/socket`. Windows defaults to the Docker Desktop Linux engine pipe. To use the Linux CLI in a selected distribution, see [Docker in WSL2](#docker-in-wsl2). Runtime checks use a disposable container and a streamed workspace archive, not a host bind mount. Networked `prepare-image` and privileged `prepare-engine --install-engine` are separate **operator-only** actions; neither runs on behalf of the worker. `--engine host` is not a sandbox: use it explicitly only for trusted checks.

On Windows, pull the pinned image in a PowerShell session that has access to Docker Desktop. Once `docker image inspect` finds it, pass the same image reference to `setup --engine docker --image … --chatgpt`. This also works for remote sessions where Docker's credential helper cannot open the interactive user's registry credentials.

### Docker in WSL2

This option requires a native Windows build whose `setup --help` lists `wsl://DISTRO`. Start with a fresh Sky prefix. In a trusted WSL2 distribution, the default Linux user must be able to run `/usr/bin/docker` against `/var/run/docker.sock` without a password prompt. Check the exact distribution name in PowerShell. Use 1–128 ASCII letters, digits, dots, underscores or hyphens, starting with a letter or digit.

```powershell
wsl.exe --list --verbose
$distro = 'Ubuntu'
$image = 'docker.io/library/python@sha256:e123d49d13f666b842ae2b925bf30703910481c67c89edc0a6b42e09d2b2168d'
wsl.exe --distribution $distro --cd / --exec /usr/bin/docker --host unix:///var/run/docker.sock info
if ($LASTEXITCODE -ne 0) { throw 'Check the Linux Docker service and socket permissions.' }
& $sky setup --engine docker --engine-endpoint "wsl://$distro" --image $image --pull-image --chatgpt
if ($LASTEXITCODE -eq 0) { & $sky doctor }
```

Check for `wsl_distribution`, `docker_available: true` and `container_cleanup_verified: true` in the doctor output. Sky starts the system `wsl.exe` with the selected distribution and a fixed Linux CLI path. It clears the Docker environment and uses the local Unix socket. It does not open a TCP port or fall back to another distribution, Docker Desktop or host checks. The provider and MCP server stay on Windows. The check container receives the selected files through a TAR stream.

For a private image, pull it inside the distribution first, then omit `--pull-image`. Build custom images inside that distribution as well. The Windows `prepare-image` command cannot pass a Windows build directory to this endpoint. Use `verify-image` and [bind a pinned image to the project](#project-images) as usual. The distribution, its Docker CLI and the daemon are trusted parts of the installation.

To run the optional integration test from the source tree, choose a profile with Python 3 in its pinned image. The test runs concurrent disposable containers and checks a binary input, output channels, a nonzero exit, cancellation, timeout and cleanup.

```powershell
$env:SKY_WSL_TEST_PROFILE = Join-Path $prefix 'runtime\engine.json'
cargo test --locked --manifest-path crates/sky/Cargo.toml --features standalone-client --test windows_wsl -- --ignored
```

### Antigravity CLI worker (experimental)

On Apple Silicon, install the official CLI separately, sign in with `agy` and disable **Use AI Credits** in its settings. In a separate Sky installation, choose a model listed by `agy models` for your account.

```sh
"$SKY" setup --native-sandbox --provider antigravity --agy-bin "$(command -v agy)" --model gemini-4-carbon-high
"$SKY" doctor
```

Use the full ID or select a level with `--effort`. MCP checks the final model ID against the allowed models after applying `reasoning_effort`. A different model reported by the CLI fails the task. Sky checks the CLI hash and `--settings` support, then passes `--settings '{"useG1Credits":false}'` on every task. A readable settings object may omit this default. Explicit `true`, a non-boolean value, or unreadable or malformed settings stop the run. The CLI runs with your user privileges. Use a dedicated account and review the candidate manually. This mode does not support `--apply`. See the [setup and test guide](ANTIGRAVITY-TEST.ru.md) for limits and examples.

### Project images

One registration and one ChatGPT sign-in can serve several projects with different images. Use a project binding to keep the installation and its OAuth session in place. If you need a separate installation, sign in there independently. Do not copy `auth/chatgpt.json` between prefixes. A refresh in one installation can invalidate the other copy.

Configure a Docker or Podman installation first. To check a project with a different local image, use the installed binary and a full image ID. Keep the installation and the project in separate directories.

```sh
"$SKY" setup --project "$PROJECT" --image "$IMAGE_ID"
"$SKY" doctor --project "$PROJECT"
```

The binding uses the canonical project path. Projects without a binding use the installation default. An unreadable or invalid binding stops the run. The operator chooses the image outside the worker request.

If a run reports `RESULT_WRITE_FAILED` or `publication_error`, inspect the receipt, `APPLY-STATUS.json` and the working files before retrying. The edit may already have been applied even though the command exited with an error.

#### Rust formatting checks on NixOS and other Linux hosts

With a Docker-backed Sky installation, build the
[Rust check image](../beta/images/Dockerfile.rust-checks) from the Sky source
checkout, then bind it to the workspace from the operator shell:

```sh
docker build -f beta/images/Dockerfile.rust-checks -t sky-rust-checks:1.90.0 beta/images
IMAGE_ID="$(docker image inspect --format '{{.Id}}' sky-rust-checks:1.90.0)"
"$SKY" verify-image --image "$IMAGE_ID" --check "cargo fmt --all -- --check" --check rustfmt
"$SKY" setup --project "$PROJECT" --image "$IMAGE_ID"
"$SKY" doctor --project "$PROJECT"
```

For a Podman-backed installation, build and inspect the same image with Podman.
Podman may return the raw image ID. Normalize the prefix before passing it to Sky.

```sh
podman build -f beta/images/Dockerfile.rust-checks -t localhost/sky-rust-checks:1.90.0 beta/images
RAW_ID="$(podman image inspect --format '{{.Id}}' localhost/sky-rust-checks:1.90.0)"
IMAGE_ID="sha256:${RAW_ID#sha256:}"
"$SKY" verify-image --image "$IMAGE_ID" --check "cargo fmt --all -- --check" --check rustfmt
"$SKY" setup --project "$PROJECT" --image "$IMAGE_ID"
"$SKY" doctor --project "$PROJECT"
```

Start a fresh MCP session using that installation. Include the workspace and
member manifests and the relevant Rust sources in the task scope. The
formatting check can be submitted as `checks: ["cargo fmt --all -- --check"]`
in the MCP request; the request does not select a host engine. The image supplies
Cargo and rustfmt independently of the Nix user profile and supports Edition 2024.
Adjust the image if your workspace needs a different Rust version or dependencies.
`verify-image` checks executable presence, not successful formatting; the run
receipt records the actual result.

### Local Responses gateway

Use a separate installation of Sky 5.0.5 or newer. Choose `loopback-responses` when the local gateway accepts streaming Responses requests, including function tools, at `POST /v1/responses`. Pass the base URL up to `/v1`. Sky accepts `127.0.0.1`, `localhost` and `[::1]` for this provider. The default gateway and `custom` continue to use Chat Completions.

Set `MODEL` to the exact route on the gateway. Export `SKY_API_KEY` in the environment that launches the client. This example uses the macOS sandbox. For Linux and Windows use the engine and image options above in place of `--native-sandbox`.

```sh
"$SKY" setup --native-sandbox --provider loopback-responses \
  --base-url http://127.0.0.1:20128/v1 --key-env SKY_API_KEY \
  --model "$MODEL" --reasoning-effort medium
"$SKY" doctor --check-model  # Sends one request that can consume quota
```

Register the installed binary once per client. Open a new session after merging the generated settings. Both shared `sky_delegate` and project-scoped `sky_run` read the saved worker configuration.

| Parent | Registration |
| --- | --- |
| Codex | `agent-config --codex` updates the profile and installs five Sky skills and a prompt hook |
| Pi, Oh My Pi, DSH, Hermes, OpenCode, Command Code | `agent-config --client pi --compact-replies` prints a fragment. Substitute `pi`, `omp`, `dsh`, `hermes`, `opencode` or `command-code` |

`install` bundles [five skills](../crates/sky/skills). Only `agent-config --codex` registers them under the current `CODEX_HOME` or `~/.codex`. Plain `agent-config` only prints settings. Other clients can import the bundled files manually. The registration result includes `info_skill.status` for `$sky-info` and `info_skill.additional` for the other skills. Existing directories and edited skills are preserved.

- `info_skill.status = installed` records the file on disk. Check `$sky-info` and `sky_delegate` in a new client session.
- `preserved` means an existing skill directory was left alone. Compare it with the bundled file.
- `unavailable` means MCP registration succeeded but the skill could not be written. Inspect the reported path and permissions.

**Auto is the default.** When `info_hook.status` is `registered`, open [`/hooks`](https://learn.chatgpt.com/docs/hooks#review-and-trust-hooks), review the installed `sky-rs sky-info-hook` command and trust it. In a new session try “Look over checkout and fix typos.”

The local `UserPromptSubmit` hook supplies a short instruction even for broad requests without a Sky mention. After discovery and at each new step the parent delegates authorized, checkable work, down to a single typo. Architecture, decisions and acceptance stay with the parent. Delegate design, images and 3D only when the user explicitly assigns them to Sky. Separate independent text or code in mixed requests. Only use inputs authorized for the provider.

The hook never stores the prompt, contacts a provider or dispatches work. The client decides what to run. Product mentions also load the reference guide. Explicit skill calls skip duplicate injection. Disabling the hook in `/hooks` stops the hint. MCP instructions remain available.

| Mode | How to use it |
| --- | --- |
| Auto | Default. Say “without Sky” for one task. |
| Ask | Set `SKY_DELEGATION=ask` before starting Codex for confirmation before delegation. |
| Manual | Set `SKY_DELEGATION=manual` for explicit assignments only. |

These modes guide the parent. They do not change tool permissions. Restart the client after changing its environment. A custom MCP launcher can opt in by setting `SKY_HOOK_LAUNCHER` under `mcp_servers.sky.env` to the absolute `command` path and retaining the exact `serve --session-projects --base` arguments for this installation. Hook trust remains a user choice.

Use `$sky` to delegate a task, `$sky-review` for a pinned PR diff, `$sky-cost` for a measured comparison including cache costs, `$sky-doctor` for offline diagnosis and `$sky-info` for product questions.

Registration appends one group to `hooks.json` or uses `config.toml` when the profile already declares hooks there. See `info_hook.file`. Sky leaves existing trust and enablement settings alone. A `preserved` status indicates a pre-existing, edited or removed hook. A `skipped` status means Sky does not own the active skill. For `unavailable`, check the reported file error. Uninstall removes only the owned, unchanged hook and skill. A different installation's MCP entry and skill stay in place.

Local session and fixed-policy servers automatically select compact receipts when the MCP handshake identifies Codex. Restart the client after upgrading. Existing registrations work unchanged. Anonymous clients retain full responses unless they explicitly opt in. Use `sky_result` with the original request ID to retrieve full usage. On fixed policies, `summary_only: false` requests a full direct receipt.

`--compact-replies` limits the receipt sent to the parent. It has no effect on provider routing. Keep the parent on a stable model and tool set when comparing sessions. For Hermes profiles with a named Responses provider, select that provider in `model.provider` and set `api_mode: codex_responses` on its entry under `providers`. For OpenCode, a dedicated primary agent can keep instructions short and consistent across tasks. For example, add this entry under `agent` in `opencode.json` and select it with `opencode run --agent sky`. Keep your existing permissions.

```json
{
  "sky": {
    "mode": "primary",
    "description": "Delegate scoped project work to Sky",
    "prompt": "Use Sky for code, tests and PR review. Delegate once, check the receipt and relevant diff. Expand for risk, gaps or explicit requirements. Never auto-apply."
  }
}
```

Each worker generates an independent `prompt_cache_key` and uses it as the gateway `session_id`. If a completed response includes `x-codex-turn-state`, Sky can send it on the next extension of the same input. Changed instructions, user input, model, tools or reasoning settings invalidate the hint. Failed and truncated streams also clear it. After two consecutive reported zero reads on comparable warm requests, Sky stops sending the hint. There are no extra model calls to warm the cache. Use [cache diagnostics](#chatgpt-cache-diagnostics) to measure worker reads separately from the parent.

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

`max_output_tokens` is the ceiling for a **single model response**, and a reasoning model charges its thinking against that same budget. New Classic installations in Sky 6.0.0 default to 24,000 tokens per response. Upgrades keep the saved value, including 12,000. Antigravity manages its own limit.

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

A higher limit lets longer responses finish but can also increase latency and cost. Each correction in Classic has its own response budget. To restore the earlier limit, run `"$SKY" config --max-output-tokens 12000`.

## Reading binary inputs

For a read-only input containing a NUL byte or invalid UTF-8, the worker's `code_read` displays hexadecimal bytes with their offsets. Each numbered row covers up to 16 bytes. Use `start` and `end` for a row range, or follow `next` for another page. Each binary page contains at most 1,024 display characters.

## Reuse one source file across tasks

If several independent tasks need the same unchanged file, start a new Codex session with `SKY_PREFIX_READ=deepseek.js codex` after registering Sky 6.0.0. On PowerShell, run `$env:SKY_PREFIX_READ = 'deepseek.js'` before starting Codex. For other MCP clients, set the variable in the server environment. For the CLI, set it for `sky-rs run --scoped`. Clear the variable and restart the client to turn it off. This option is off by default.

Use one exact project-relative path already granted for reading or writing. The option grants no extra access. Check-only inputs and the task file are excluded. Sky uses one ordinary `code_read` and places its untrusted tool result before the task contract in the provider request. The read costs a tool call and input tokens. It must fit in one page, 12,000 bytes and the available context. When the file is ineligible, the worker can still use its usual tools. Leave `prefill_sources`, `prefill_references` and `SKY_STUDY_PREFILL_CORE` off for this mode.

Sky reads the current snapshot each time. It keeps no cross-task copy for this feature. A changed file, model or tool set can reduce reuse. For a fair test, include the first request and compare the sum of cached input tokens divided by the sum of input tokens, absolute uncached input, missing counters and completed checks. [PR #99 measurements](https://github.com/teo-nex/Sky/pull/99) cover independent edits to one original file.

## ChatGPT cache diagnostics

With ChatGPT sign-in or `loopback-responses`, read the run's `events.jsonl`. Each `responses_prefix` event reports the matching leading input items and their serialized size compared with the preceding request. Each `responses_usage` records the token counts the provider returned. Only the provider's cached-input count measures a cache hit. Compare the first and subsequent turns separately, and record the worker model and provider. In 4.8.7, `model_unchanged` in the prefix event identifies whether the model stayed the same. A change of model excludes model-specific response IDs and encrypted reasoning from local replay. Budget the first call to the new model at its uncached input rate until its receipt reports a hit. An absent count is unknown. In 5.0.7, direct ChatGPT workers use a random key per worker and credential by default. An operator can supply `SKY_PROMPT_CACHE_KEY` to group direct requests explicitly. Gateway session IDs remain independent. Prefix diagnostics contain counts and flags and omit message bodies and key values.

In 5.0.9, two warm misses could cause direct ChatGPT to omit the routing hint for two requests. An internal budget reminder could also start a new user turn.

Since 5.0.10, Sky keeps the first valid routing hint from a completed direct ChatGPT response for strict continuations of the same turn, including after zero cached tokens. Sky attaches budget and repair reminders to tool results. Each direct worker uses a random session ID, even when the operator sets a shared prompt key. A new user or instruction turn, changed prefix or settings, repeated input, failed or incomplete stream, or session change clears the hint. The local Responses gateway still disables hints for the remainder of a turn after two consecutive reported zero reads on comparable requests with at least 1,024 previous input tokens. Neither route sends extra inference requests to warm the cache.

Use the local log to distinguish client behavior from provider accounting.

| Event | Fields | Interpretation |
| --- | --- | --- |
| `responses_prefix` | `cache_key_unchanged`, `session_id_unchanged` | Same as the preceding request in this session. A new session starts with `null`. |
| `responses_prefix` | `previous_input_is_prefix`, `turn_state_sent`, `turn_state_reason` | A matching prefix can still start a new user turn. The reason explains whether Sky continued, reset or lacked a hint. |
| `responses_usage` | `turn_state_received`, `turn_state_matches_sent`, `turn_state_available` | A header was received, it matched the sent value, and a hint remains available for reuse, respectively. Comparison is `null` if either value is absent. |

These fields omit keys, session IDs, routing tokens and their hashes. They describe the client and HTTP response. The backend machine and cache contents remain provider-controlled. Only a positive reported `cached_input_tokens` confirms a read.

For direct ChatGPT and `loopback-responses`, Sky can retry a rejected HTTP 429 once when a single `Retry-After` header specifies 0–5 whole seconds and the original deadline leaves more than five seconds after waiting. The minimum delay is one second. A `responses_retry` event identifies the logical request and delay. Missing, ambiguous, date-based or longer delays stop immediately. Interrupted streams and quota errors inside an HTTP 200 stream are terminal.

Per-run receipts include reported cache writes and their 30-minute and 12-hour breakdown when available. `known_tokens` can recover usage from the event stream after an interrupted worker. A missing counter stays unknown. Input includes cached tokens. For the cost of a delegated task, add the parent client's usage at its own model rates. [Разбор квитанции и стоимости](RUN-DIAGNOSTICS.ru.md)

## Task and MCP commands

### Prepare a single task

A trusted host can bind a single request to a fixed local policy. Store an operator-owned JSON file outside the project with the fields `policy_sha256`, `request_id` and `task`. Hash the exact file bytes including the final newline. Supply both trusted files and their hashes at startup.

```sh
sky-rs serve --policy "$POLICY" --policy-sha256 "$POLICY_SHA" \
  --prepared-request "$REQUEST" --prepared-sha256 "$REQUEST_SHA"
```

The worker starts when the client calls `sky_run {}`. A repeat with the same request ID and task returns the saved result. Use `sky_result {}` for the full receipt. This mode requires a local fixed policy without parent feedback or plan handoff. Keep the files and hashes under operator control.

A host that already checks and imports candidates into an isolated copy can wrap its tools with [scripts/sky_delivery.py](../scripts/sky_delivery.py). The host must independently bind the verified receipt and file hashes to the intended copy before writing. The adapter requests the candidate, transfers it and runs the public check in sequence. Normal delegation still leaves the project unchanged. [Пример интеграции](QUICKSTART.ru.md#перенос-в-изолированную-копию-одним-вызовом)

### Table calculations

Workers can use `code_compute` on a granted CSV, TSV or JSON array of records with 1 to 96 rows. Use actual column names and unique IDs of up to 64 ASCII letters, digits, dots, hyphens or underscores. Measures are integers.

- `knapsack(["id","group","cost","value"],100,2)` picks at least one entry, at most one per group. It allows a total cost of 100 including a gap of 2 between entries. Higher value wins, then lower total cost, then the lexicographically smallest sorted list of IDs. Costs must be positive. Use the ID column again as the group for independent entries.
- `earliest_path(["id","from","to","depart","arrive"],"A","B",10,3,["X"])` starts at A at or after 10, allows at least 3 time units between legs and skips X. Each arrival must follow departure. Earliest arrival at B wins, then fewer legs, then the lexicographically smallest sequence of IDs. Use an empty list when nothing is excluded.

Pass the original capacity and gap to `knapsack`. Three items costing 20, 30 and 40 with a gap of 2 use 94 units, leaving 6 of 100. Sky can flag a discrepancy in the used or remaining capacity even if the IDs agree.

For each SQL call, supply the source in `path`. Query the `data` table using the column names from the file. For conditional expressions use `CASE WHEN … THEN … ELSE … END` or `iif(condition, yes, no)`.

An infeasible query returns `null`. Input, computation and reply limits still apply. When a single JSON file written in full appears to disagree with the computed IDs or their order, Sky can ask the worker to review the result once within its remaining budget. Review does not guarantee a correct answer.

### Delegate a task through MCP

Codex registration also sets a 300-second default for Code Mode `exec` calls when the target profile enables `code_mode` or `code_mode_only` and has no explicit wait. Re-registering upgrades an unchanged 120-second default only when the previous Sky receipt identifies it as managed. This affects all Code Mode cells in that profile. It does not enable Code Mode. Explicit cell directives still win. The setting is read by a new Codex process, including an inner app-server that loads this profile. An independent client with its own configuration controls its own timer. Uninstall removes an unchanged Sky-managed default.

If the client yields early, resume the same cell with `functions.wait`. Avoid a second delegation. The timer controls when the client returns control, independently of the worker deadline.

On a text-only stop before submission, an ordinary MCP worker receives one reminder in the same workspace within the original time, context, turn and tool limits. Another text-only stop yields `INCOMPLETE_SUBMISSION`. Delivery still requires an explicit completion and successful checks. Plain CLI `run`, workspace reports and parent review retain their own completion rules.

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
| `source_set` | Alternative to `read`, `write` and `create` for a single-file fix in one package, with a literal target or a worker-selected file. See below. |
| `checks` | One to sixteen commands to run in the configured check environment. |
| `return_file` | Optional path from `write` or `create`. A successful receipt can include up to 4,096 bytes of verified UTF-8 content inline. |

Session delegation snapshots only selected files. Its working set is bounded at 2,048 files, 4 MiB per file and 32 MiB total. The worker context has a separate default ceiling of 192,000 bytes. For a CLI job that should also snapshot just the declared files, pass `run --scoped`. [Worker context and model grants](#other-native-commands)

For literal replacements, include a representative file or excerpt under `check_inputs` with its original indentation and line endings. Run the transformation against it and check the output. A syntax check alone cannot detect a missing anchor.

In Sky 6.0.0, a second and fourth failure of the same set of checks can prompt the worker to inspect the diagnostic and change approach. The local `verification_repeated` event records the round count, whether the revision and diagnostics matched the previous failure and whether Sky stopped. Four consecutive identical failures on one revision, or three repetitions of the same two failing revisions and diagnostics, stop with `NO_VERIFY_PROGRESS`. Reads and edits between checks do not count as verification rounds. A passing check suite breaks the streak. A changed failure set, timeout, truncated output or ambiguous verification batch also breaks it. The original checks remain required. The v1 telemetry summary groups this local error under `TOOL_FAILED`.

If the parent knows the package and a distinctive string but not the exact file, it can send one `sky_delegate` request without first listing or searching the package:

```json
{
  "project": "/absolute/path/to/project",
  "request_id": "parser-1",
  "task": "Make parse_record handle empty fields.",
  "source_set": {"files": "records/*.py", "edit_contains": "def parse_record("},
  "check_inputs": ["test_records.py"],
  "checks": ["python3 -B -m unittest test_records"]
}
```

In Sky 6.0.0, `files` selects non-hidden UTF-8 source files in one directory (`*.py` for the project root). Supported suffixes include `py`, `rs`, `go`, `js`, `jsx`, `ts`, `tsx`, `java`, `kt`, `swift`, `c`, `h`, `cc`, `cpp`, `hpp`, `rb`, `php` and `cs`. Sky scans up to 2,048 directory entries without descending into subdirectories. Files in `check_inputs` remain pinned for verification and are excluded from target selection, even if they contain the literal. If no eligible files remain, Sky stops before inference.

- Supply `edit_contains` to grant writes to the only file containing a case-sensitive, single-line literal. It must fit in 256 UTF-8 bytes and have at least three bytes after trimming whitespace. Comments and strings count. Zero or multiple matching files stop the request before inference.
- Omit `edit_contains` to let the worker choose among up to 64 eligible files. Sky permits at most one changed file. The native model receives instructions to make a minimal edit and batch verification. The Antigravity CLI receives the limit in both the prompt and `SKY-BRIEF.md`, and Sky runs the checks itself. Sky rejects a candidate that exceeds the limit.

Use exact paths if only part of the group may be shared. Sky saves the resolved paths with the job. Replaying a request never expands the group again. Explicitly granting write access to a check input remains an error.

Check snapshots exclude `.git`, including the index. Use checks that read the selected files directly. Sky rejects plain `git diff --check` before inference. A raw `git diff --no-index --check` can return 1 even for a clean edit, which would fail the check. Prefer a file linter or a project test that exits zero on success.

Make a single `sky_delegate` call and wait for the reply. Require a successful MCP result and `state: SUCCEEDED`. Inspect the check results, changed paths and relevant diff under `candidate`. Use the existing checks as evidence. Expand review if the change is risky, the evidence is incomplete or there is a specific requirement. MCP leaves the source project untouched. Apply only authorized changes. On Windows transfer them manually. Verify the affected behavior after transfer.

For a [PR review](pr-review.md), pass a pinned diff via `read` and authorize only a findings report in `create`. Verify the cited evidence before relying on it. Use a separate task for any requested code changes.

If the client disconnects after the native worker started, reconnect to the same installation. Call `sky_result` with the original project and ID, for example `{"project":"/absolute/path/to/project","request_id":"empty-search-1"}`. The worker can finish and save its receipt after disconnection. The full `sky_result` reply exposes the current `state` and a `final` record when available. After `SUCCEEDED`, read `final.result.candidate` and `final.result.checks`. `sky_status` reports state and `sky_cancel` requests cancellation. Use a new ID when changing the task, scope or checks. Starting another delegation with a new ID can spend a second worker budget.

### Other native commands

For a short text deliverable, set `--return-file PATH` on `agent-init` or pass `return_file` to `sky_delegate`. The path must be in the job's exact write or create scope. After successful verification the terminal reply includes `verified_artifact` with the path, byte count, SHA-256 and UTF-8 `untrusted_content`. Clients can display it without a second read. Binary files, missing files and content over 4096 bytes use the standard candidate receipt. Treat artifact text as project data.

Before calling the worker model, Sky looks up required check executables in the pinned image for Docker and Podman. On native macOS it uses the sandbox’s configured Python, Rust toolchain and fixed executable search directories. If the receipt reports `CHECK_EXECUTABLE_MISSING`, use `check_id` and `executable` to identify the check. Choose an equivalent command supplied by the image, or configure an image containing the required tool and rerun. For a check such as `sh -c ...`, Sky can confirm the shell up front. Commands inside the script run during verification. If the session ends after a check fails, `last_failed_check` can carry its ID and exit code alongside the session error.

- `run --project DIR --task TEXT --write FILE --check COMMAND` returns the verified candidate. `--task-file`, `--task-stdin`, `--scoped` and explicit read/create paths are supported. On macOS and Linux, add `--apply` only if source edits are intended. On Windows, review and transfer the verified candidate yourself.
- `work --prepare` creates a dedicated `Inputs` directory; add `TASK.md` and use `work` to produce a Markdown report. `watch [RUN_ID] [--follow]` reads local run evidence.
- `agent-config --codex` registers the session-scoped MCP server. `agent-init` instead generates a fixed-project policy; `--project-local` or `--codex` also installs project integration files. Use `agent-doctor` / `agent-remove` for the corresponding project or policy. Remove project integrations before uninstalling their prefix.
- `connect --codex --codex-handoff-only` with an explicit project scope installs the read-only plan profile. Reconnect with the project or the policy path and digest. Connection checks use zero model calls.
- Codex integration places the Sky block at the start of the active root instructions, including a nonempty `AGENTS.override.md`. After editing that file, remove the whole block from its opening through closing HTML comment and keep your own changes. Run `agent-remove --project PATH` again to finish removal. Project removal preserves independently issued fixed policies. For older registrations with uncertain policy ownership, the operator can explicitly revoke a leftover policy by digest.
- `serve --session-projects` supports bounded delegation to the active project, using the configured worker model and a default ceiling of 192,000 context bytes. The operator can append `--allow-model NAME` (repeat per permitted model) and `--max-context-bytes N` (1–512,000) to the MCP server launch arguments. Each `sky_delegate` request may select a granted model and a context limit within the ceiling. With no requested limit it receives the smaller of 192,000 and the operator ceiling. `serve --policy PATH --policy-sha256 HASH` launches only native workers. `connect`, `onboard`, and `demo --allow-model-calls` provide fixed-policy setup and a disposable task.
- `benchmark --against codex --codex-home DIR --model NAME --allow-model-calls` runs **two real model-backed arms** and writes `BENCHMARK.json`. [Price the saved report offline](BENCHMARKS.md) with the actual model rates and cache counters. It is not part of installation or readiness checks. The author's [core benchmarks](NATIVE-RUST-BENCHMARKS.md) remain development tools, not installation dependencies. The report exposes coverage in `usage.state` and origin in `usage.usage_evidence`. When both arms pass, `sky_minus_codex_tokens` includes each input, output or cached-input delta for which all three participants report that counter on every attempt. A missing output count can leave input and cache deltas intact. The arm receipts retain any partial sums and estimates. The legacy `worker_reasoning_effort` and the explicit `worker_reasoning.configured` both contain the configured worker effort. `worker_reasoning.recorded_request_fields` counts included levels, omitted fields and unknown values across recorded worker requests. With no route receipts this field is `null`. The provider’s actual choice is unknown and appears as `worker_reasoning.provider_selected: null`.
- `uninstall --yes` requires a verified installation receipt. Nonempty run evidence requires explicit `--purge`. On Windows invoke uninstall from the original binary outside the installation.

## Verification boundary

The [stage-one notes](sky-rs-stage1.md) and [recorded benchmark results](../benchmarks/results/pr22-linux-macos.json) describe earlier revisions. They do **not** establish OAuth interoperability, container isolation, performance or parity for this revision. The release notes list the qualification for the downloadable artifacts. Old release archives, research scripts and comparison harnesses are retained; they are not repackaged as native releases.

Historical local optimization measurements are in [sky-rs-optimization-20261129.md](sky-rs-optimization-20261129.md). They cover an earlier candidate’s dependency count, footprint, large-tree A/B, startup and macOS native-task performance.
