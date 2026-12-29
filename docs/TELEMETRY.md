# Telemetry in Sky 6.0.0 Classic

[Русский](TELEMETRY.ru.md) · [Install Sky](sky-rs-port.md#build-and-install) · [Source](../crates/sky/src/bin/sky-rs/telemetry.rs)

**Telemetry is on by default for new installations.** Choose **n** at the installer prompt to turn it off. For a script or an agent, add `--no-telemetry` to `install`. The choice applies before the first task. Installation itself sends no report. Sky 5.0.8 has no automatic sender.

## Your controls

Run the binary from the installation you want to manage. If it is on your PATH, use the commands below. The [install guide](sky-rs-port.md#build-and-install) uses `"$SKY"` on macOS and Linux, and `& $sky` in PowerShell.

| Command | What it does |
| --- | --- |
| `sky-rs telemetry status` | Shows the effective setting, destination and latest local delivery status. |
| `sky-rs telemetry off` | Stops future uploads for this installation, forgets its key and remembers your preference for future installs. |
| `sky-rs telemetry on` | Turns reporting back on with a new key. Only tasks started after reactivation qualify. |
| `sky-rs telemetry preview` | Shows the JSON body currently eligible for upload. It omits the private installation key. |
| `sky-rs telemetry local --days 7 --logs` | Reads local receipts for seven days, including periods when reporting was off. The range is 1–30 days. |
| `sky-rs telemetry diagnose --days 7` | Shows local errors by code, distinguishing zero, positive and unknown model attempts. Includes offline periods. The `details` field breaks down a subset already counted in `errors`. This command never uploads data. |

For legacy 4.9.2 runs missing a status, the local report counts a success only if the matching receipt and complete journal both confirm successful submission. Automatic reports and previews exclude these records.

These commands work offline. Turning reporting off leaves previous uploads and local task records in place. A request already in transit may finish. Set the preference separately in other existing installations and on remote runners.

With a terminal, Enter accepts the displayed default. With no prompt, Sky uses your saved choice or defaults to on. Use `--telemetry=off` or `--telemetry=on` for an explicit choice. Sky stores the install setting in `telemetry.json` inside the prefix. Keep that file private. The home-directory preference `.sky-telemetry-default` holds only an on/off choice. A missing or unreadable installation setting disables sending.

Set `DO_NOT_TRACK=1` or `SKY_TELEMETRY=off` in the environment of the Sky process to suppress reporting. During installation either variable creates an installation with reporting off. During a task they override an enabled setting for that process. Restart a running MCP client after changing its environment. If the client filters environment variables, use `sky-rs telemetry off` on the runner.

## What leaves the machine

Sky uses worker statistics to estimate active installations, find common failure codes and measure token and cache use. The [report builder](../crates/sky/src/bin/sky-rs/telemetry_report.rs) reads local receipts and selects only these fields.

- UTC day, system family, Sky version, counts by outcome, error and handoff categories, duration and model attempts.
- When space permits, Sky 6 counts failures and timeouts per code with zero, positive or unknown model attempts. An attempt does not confirm delivery. Four optional counts refine existing totals for an unavailable container engine, missing image, denied subprocess or stalled verification. Missing breakdowns are not zeros.
- Reported worker input, output and cached input tokens, plus the number of requests with cache data and cache hits when available. Coverage counts distinguish missing data from zero.
- Up to 100 recent events with day, UTC hour, fixed status and code, and elapsed milliseconds. No raw log lines.
- A random installation key in the HTTPS authorization header. The server stores its hash. A reinstall or reactivation can count the same person twice. Counts describe reporting installations and do not establish unique people.

GitHub counts archive downloads since release, including repeats. Active installations count keys that reported task results in the selected period. Each worker run represents a task with a recorded outcome, including failures and cancellations. Downloading, installing or connecting an MCP client adds no runs by itself.

Reports exclude prompts, code, responses, file paths, project and user names, model names, provider credentials and raw error text. Worker execution still uses the model provider you configure. Its requests are separate from telemetry. The telemetry service sees the network address during transport. Access logging is disabled for this route.

## Delivery and retention

After eligible CLI or MCP tasks, a [background process](../crates/sky/src/bin/sky-rs/telemetry/send.rs) can send a rolling 30-day summary to `https://nexcoreai.ru/sky/v1/summary` in Russia. It batches completions, limits each payload to 32 KiB and waits at least 65 seconds between attempts for the same key. There is no model call for telemetry. Sky returns the task result without waiting for the server.

In Sky 6, one helper waits for the next delivery window and includes tasks that finished during the wait. No extra task is needed. A network failure or HTTP 408, 429 or 5xx response can trigger one retry with the same rate limit. Running `sky-rs telemetry off` cancels a pending send. If the process exits before sending, the next task can trigger delivery. The published 5.0.9 and 5.0.10 clients require another task after the interval to report completions during the wait.

Sky keeps every daily counter and fits the most recent events into the remaining space. If the counters alone exceed 32 KiB, preview reports the limit and the sender records `unavailable`. The local report still includes the full totals and up to 100 events with `--logs`.

The server holds the latest pending report for up to seven days. The author's private Mac receives it over SSH. Once the Mac saves and acknowledges that revision, the server clears the queued body. An inactive key hash expires after 30 days. The dashboard covers 30 UTC days. Older local totals are pruned on refresh or next launch. A local mapping for delayed deliveries expires after 38 inactive days when the inbox opens. No public dashboard or public report retrieval is provided.

`sent` means the relay accepted a summary. It does not confirm the Mac has collected it. `unavailable` means delivery failed. `attempted` records an attempt without a recorded outcome. Missing reports do not change Sky's checks, worker result or exit status.
