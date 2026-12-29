# Sky Turbo preview

Sky Turbo is an optional Rust CLI and MCP server for small, testable changes. It can ask a worker to edit several files and run checks in one tool call. The [standard Sky package](../../README.md#install) continues to ship `sky-rs`. Building Turbo leaves your existing installation, settings and telemetry alone.

## Sky 6.0.0 preview

This build combines [Compact E16](https://github.com/teo-nex/Sky/pull/122) with queued cancellation and support for typed container fields. Both binaries report package version `0.1.0-beta.6.0.0`. Use the source revision to identify the build.

**Leave auto-apply off while evaluating Turbo.** A queued task can be cancelled before its first provider call. See [MCP admission and cancellation](#mcp-admission-and-cancellation) for active requests, batch members and process restarts. After a disconnect, query `sky_status` and `sky_result` with the original project and request ID.

New Turbo setups allow 24,000 output tokens per task, shared across turns. Each request can spend only the remaining budget. The lower of the provider configuration and the task's `max_output_tokens` applies. Both accept 1 to 64,000. A saved provider limit of 12,000 still applies after upgrade.

Full receipts include provider attempts, missing usage and reasoning counters. Missing usage is unknown. An incomplete request can still cost money. The default provider read timeout is 310 seconds. Set `SKY_PROVIDER_READ_TIMEOUT_SECS` to an integer from 1 to 600 to change it.

For a single output file, an explicit declaration such as `Return only JSON {"count":integer,"label":string}.` enables an additional shape check. See [explicit JSON declarations](#explicit-json-declarations) for supported types. Keep checks for the actual values. For long input lines, resume with the reported line and UTF-8 byte offset together.

## Build and inspect

Use a recent stable Rust toolchain with the 2024 edition, a C compiler and Python 3.11 or newer for the smoke test. From the repository root on macOS, run

```sh
cargo build --locked --release --manifest-path crates/sky-turbo/Cargo.toml
TURBO="$PWD/crates/sky-turbo/target/release/sky-turbo"
"$TURBO" --version
"$TURBO" doctor
"$TURBO" bench
```

If you set `CARGO_TARGET_DIR`, use its `release/sky-turbo` instead. On macOS and Linux, Turbo uses a private `~/.sky-turbo` directory by default. Set `SKY_TURBO_HOME` or pass `--base DIR` to choose a separate directory with permissions `0700`. Keep it outside your project. `doctor` checks the store, execution mode and provider configuration locally. It does not contact the model or validate a subscription.

**Check the execution mode before you delegate.** On macOS, Turbo defaults to Seatbelt. Verification can read the candidate. Python compute gets a separate snapshot of the files in `read`, with no writable targets or check-only files. Both run without network access. Checks that need to write build artifacts can fail in this mode.

On other POSIX systems, Turbo refuses delegation by default. Use `SKY_TURBO_TRUSTED_HOST=1` only in a disposable, isolated environment where you accept execution of shell checks and model-generated Python with host access. The switch also disables the default sandbox on macOS. The optional `SKY_TURBO_WARM_PYTHON=1` keeps a Python process for trusted inline checks only. Avoid that option for tests requiring fresh interpreter state.

## Using full inputs with Turbo

Turbo recommends one `batch_edit_verify` for ordinary edits and one `compute_and_verify` for calculations. A short reminder about SQL or citations appears only when the task or a text preview signals that it is relevant. These hints leave the tool permissions and verification policy unchanged.

The worker may see only a preview of a large table. For a large JSON array embedded in a short text document, the preview can show the surrounding instructions and an exact byte range for Python. For calculations, list the original data under `read`. Python in `compute_and_verify` can open each complete staged file by its relative path. For example, it can read every row in `data/orders.csv`, sum the totals and print the result for an output file in one call. Checks receive a separate copy of the project inputs. Use `check_inputs` for files needed only by verification.

For an exploratory `compute_and_verify` call, omit `path`. Turbo returns the output to the worker without writing a file or running checks. Supply `path` for final output only. Every line printed to standard output goes into that file, including diagnostic messages.

Turbo ends a turn when the requested checks pass. A check that only parses JSON will accept incorrect totals. Test the condition you care about, such as totals by group or SQL results on a small fixture. A verified receipt covers the supplied checks.

## Windows x64

Run the native `sky-turbo.exe` from PowerShell or a Windows MCP client. Start **Docker Desktop in Linux container mode** with its CLI installed under `%ProgramFiles%\Docker\Docker\resources\bin`. The CLI and MCP server run on Windows. Only shell checks and Python computation run inside disposable Linux containers. You do not need a host Python installation, Git Bash or a WSL terminal to use the executable.

If building from source, install the MSVC Rust toolchain and Visual Studio C++ build tools. From the repository root, run

```powershell
cargo build --locked --release --manifest-path crates/sky-turbo/Cargo.toml
$turbo = (Resolve-Path .\crates\sky-turbo\target\release\sky-turbo.exe).Path
```

If you already have the executable, set `$turbo = (Resolve-Path .\sky-turbo.exe).Path` from its directory. Install the pinned Python image once. Turbo never pulls an image automatically.

```powershell
$image = "docker.io/library/python@sha256:44cf1793efa7c7a476bb0f2cff81443f4a072c90c1cb127e2924933daa3e8c64"
docker --host npipe:////./pipe/dockerDesktopLinuxEngine pull $image
& $turbo doctor
& $turbo bench
(& $turbo agent-config --codex | ConvertFrom-Json).codex_toml
```

This also works in Windows PowerShell 5.1 with a legacy console code page. When piping CLI JSON, Turbo escapes Unicode as JSON sequences so `ConvertFrom-Json` restores the original paths. The MCP stream stays UTF-8.

Look for `"ok":true` and `"checks_engine":"docker-desktop"`. Print the MCP configuration with `agent-config` and follow [Connect a provider](#connect-a-provider). Keep `%LOCALAPPDATA%\sky-turbo` separate from standard Sky. For a custom `--base`, use a new absolute directory under an existing local parent. Turbo creates it with a private ACL. It refuses shared directories, directory junctions and remote drives.

Use a local drive for `project`, for example `"C:\\work\\demo"` in JSON. Keep file grants relative with forward slashes, such as `"src/value.py"`. Checks use `/bin/sh` in the image. The default image has Python 3.12 and basic shell utilities. For another toolchain, set `SKY_TURBO_IMAGE` to an installed, trusted Linux image pinned by ID or repository digest. It must provide Sky's shell, tar and core utilities, plus Python 3 for compute.

The Docker engine receives a copy of the candidate over stdin. Checks have no network or host mounts. Compute receives only copies of `read` files. With no read grants it starts in an empty directory. If the engine or image is missing, Turbo refuses delegation before contacting the worker. Neither `SKY_TURBO_TRUSTED_HOST` nor `SKY_TURBO_WARM_PYTHON` enables host execution on Windows.

## Connect a provider

For a Chat Completions gateway, set `SKY_PROVIDER=openai`, `SKY_BASE_URL` to the API root including `/v1`, `SKY_MODEL` to a model with tool support and `SKY_API_KEY` through your client environment. Use HTTPS for remote providers. Plain HTTP is allowed on loopback. `SKY_PROVIDER=anthropic` selects the Messages adapter. The official API endpoints also accept their corresponding `OPENAI_API_KEY` or `ANTHROPIC_API_KEY`. Custom endpoints require an explicit `SKY_API_KEY`.

The experimental `chatgpt` adapter uses Responses. `setup --chatgpt-from DIR` explicitly copies a compatible `auth/chatgpt.json` into a fresh Turbo base. A copied session is a credential. Keep it private. Turbo limits session use to the original endpoint. Never put an API key in CLI arguments, project files or checked-in MCP settings.

```sh
"$TURBO" agent-config --codex
```

Review the printed `codex_toml` and add it to your client if you want the separate `sky_turbo` server. The command only prints configuration. Make sure the server receives the chosen provider variables. Keep the existing `sky` server for standard tasks.

## Delegate one change

Pass `sky_delegate` an absolute project directory, a fresh request ID and a focused acceptance check. For a project containing `value.txt` with the text `before`, try

```json
{
  "project": "/absolute/path/to/scratch-project",
  "request_id": "example-001",
  "task": "Replace before with after in value.txt.",
  "write": ["value.txt"],
  "checks": ["test \"$(cat value.txt)\" = after"]
}
```

- Use `read` for context, `write` for existing targets, `create` for new files and `check_inputs` for files needed only during verification. Check-only contents stay out of the initial prompt and `code_read`. Paths, commands and test diagnostics may reach the model. Keep secrets out of all inputs and output.
- Opt in to local discovery with `scope_dir` and `query`, or to import discovery with `auto_context`. Explicit lists give the narrowest scope. Supply checks that actually distinguish a correct result. Turbo can detect some project checks if the list is empty.
- Inspect `state`, `checks`, `changed_files` and `candidate`. The inline diff can be truncated. Call `sky_result` with the same `project` and `request_id` to recover the receipt. `sky_apply` also requires its `apply_token`. Changed inputs or an altered candidate invalidate the token. Keep `auto_apply` off unless you intend immediate changes to the project.
- `sky_delegate_batch` accepts up to eight independent tasks. Repeating a verified task with a fresh ID can reuse a local candidate, run the checks again and return a new token. `usage.cache_hit` describes this local reuse. `usage.cached` counts provider-cached input tokens. Set `enable_cache` to `false` to disable local reuse.

The private base contains candidate copies, checks and SQLite receipts. Protect it like the original project. Turbo has no standard Sky telemetry sender.

## Reproduce the offline checks

```sh
cargo test --locked --manifest-path crates/sky-turbo/Cargo.toml
# macOS with Seatbelt
python3 -B crates/sky-turbo/tests/mcp_cli.py "$TURBO"
python3 -B crates/sky-turbo/tests/cancel_mcp.py "$TURBO"
python3 -B crates/sky-turbo/tests/queued_mcp.py "$TURBO"
python3 -B crates/sky-turbo/tests/progress_mcp.py "$TURBO"
```

On Windows with Docker ready, run the same Cargo test command and `python -B crates/sky-turbo/tests/mcp_cli.py $turbo`. Without Docker, use `cargo test --locked --manifest-path crates/sky-turbo/Cargo.toml windows_offline` and `python -B crates/sky-turbo/tests/mcp_cli.py $turbo --windows-offline` to check local paths and refusal before provider access.

The MCP test uses a loopback fixture. `bench` uses scripted tool calls, measures local time and estimates token costs and end-to-end latency. It cannot establish savings on your provider. For a live comparison, include parent and worker usage, retries, cache pricing, time and acceptance on identical tasks. See [benchmark methodology](../../docs/BENCHMARKS.md) and [the original contribution by tohumi](https://github.com/teo-nex/Sky/pull/103).

## Optional assignment preview for the parent

When an assignment is already approved for the parent model, a Python host can
include a short preview before the first tool call. Import the helper from
`crates/sky-turbo/host` and pass the approved UTF-8 bytes directly.

```python
from assignment_preview import assignment_preview

prompt += assignment_preview(approved_assignment)
```

The helper performs no file access. It labels the text as untrusted, quotes it
as JSON and includes up to 1024 source bytes. Longer inputs use the first and
last 512 bytes trimmed to UTF-8 boundaries and set `complete` to false.
Empty, NUL-containing, invalid UTF-8 and oversized JSON payloads are omitted.
Keep the original assignment accessible. A partial preview can omit critical
requirements. Never include check-only files, private inputs or credentials.
The host must enforce permissions independently of the prompt. The helper is
opt-in and does not change the worker executable, grants or checks.

Run `python3 -B crates/sky-turbo/tests/test_assignment_preview.py` from the
repository root to verify the adapter locally.

## MCP admission and cancellation

Match replies by JSON-RPC ID. The stdio server queues up to eight pending
operations and returns -32000 when the queue is full. On this connection,
`sky_status` can report `QUEUED` for an accepted delegation before a worker
starts. `sky_cancel` can then reserve a terminal receipt with zero provider
attempts. Use the same project and request ID for status and cancellation,
including an individual task in a batch. A pending queue is process-local.
An acknowledged cancellation is durable. An accepted but unstarted task
without a receipt is lost on process exit.

For an active request, cancellation does not interrupt an HTTP read.
Usage can arrive after cancellation. Check `sky_result` again after the worker
returns. `APPLYING` and terminal states cannot be cancelled. A stale
`RUNNING` receipt after a process crash records usage, not a resumable job.
Check the original client before retrying and use a new request ID for a
confirmed new attempt. Test with `python3 -B tests/queued_mcp.py "$TURBO"`
from this crate on macOS with the release binary.

## Explicit JSON declarations

For one output file, a turbo task may declare its exact top-level fields, e.g.
`Return only JSON {"name":string,"values":array,"info":object}.`
Recognized types are integer, number, boolean, string, array, object and null.
An all-null literal is treated as an example. Fields inside containers are not
validated. This check is additive and never substitutes for project tests.
It can reject wrappers and return a format diagnostic without rewriting data.
