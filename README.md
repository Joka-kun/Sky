<h1 align="center"><img src="site/assets/sky-logo.svg" width="280" alt="Sky"></h1>
<p align="center"><strong>Sky v5 Beta</strong> · A Rust worker for coding agents</p>
<p align="center"><a href="https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.5.0.3">Download</a> · <a href="docs/sky-rs-port.md">CLI and MCP</a> · <a href="docs/QUICKSTART.ru.md">Установка</a> · <a href="docs/SKY-5-REMOTE.ru.md">SSH и вход</a> · <a href="docs/RESEARCH.md">Research</a> · <a href="docs/RESEARCH.ru.md">Исследование</a></p>

Sky lets an agent delegate a coding task with a list of files it can change and a command that should pass. The worker edits a separate copy and returns the candidate, check results and usage. You decide what to apply.

**New in v5** — keep the project and its dependencies on a Linux server. Your agent can run on a Mac, select a named SSH target and review the result without a local clone. The server controls file access, checks and job limits.

**New in 5.0.3** · [Run Antigravity CLI as a local worker](docs/ANTIGRAVITY-TEST.ru.md) with an exact model ID from `agy models`, including Carbon, Neon and Hydrogen. Sky checks the macOS sandbox before calling a worker when a task needs sandboxed commands. The experimental integration was tested with an offline CLI fixture on Apple Silicon. Live subscription access remains unverified.

## Choose where the project lives

| Project | How to start | Where checks run |
| --- | --- | --- |
| On this machine | [Install and configure `sky-rs`](docs/sky-rs-port.md#build-and-install) and connect your MCP client | Native sandbox on Apple Silicon, Docker on Windows x64, Docker or Podman on Linux x64 |
| On a Linux x64 server | Install the same build at both ends, [pin the server policy](docs/sky-rs-port.md#try-the-ssh-workflow) and register `sky_remote` | On the server, in a container without network access |

With SSH, choose where to authenticate the model. In controller mode the Mac sends requests to the provider. In server mode the runner does. Selected project content can reach the model in either mode. The server keeps the working copy.

## Try a local task

Download the archive for your platform and [SHA256SUMS](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.5.0.3/SHA256SUMS) into an empty directory. Open a terminal there. Use a fresh installation directory with at least 5 GiB free for runs. Keep [4.9.2](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.4.9.2) separately for rollback.

**macOS on Apple Silicon** · [Download the archive](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.5.0.3/sky-native-0.1.0-beta.5.0.3-macos-arm64.tar.gz) · [Linux and Windows instructions](docs/sky-rs-port.md#build-and-install)

```sh
ARCHIVE=sky-native-0.1.0-beta.5.0.3-macos-arm64.tar.gz
SKY="$HOME/.sky-native-5.0.3/bin/sky-rs"
awk -v f="$ARCHIVE" '$2 == f {print}' SHA256SUMS | shasum -a 256 -c - &&
  mkdir -p sky-package && tar -xzf "$ARCHIVE" -C sky-package &&
  ./sky-package/sky-rs install --prefix "$HOME/.sky-native-5.0.3" &&
  "$SKY" verify
```

After verification, run these commands in the same shell for ChatGPT and the macOS sandbox. Sign in when prompted. [Other providers and check engines](docs/sky-rs-port.md#configure-a-check-engine-and-model)

```sh
"$SKY" setup --native-sandbox --chatgpt &&
  "$SKY" doctor &&
  "$SKY" agent-config
```

Check that `doctor` reports `"ok": true`. For Codex, run `"$SKY" agent-config --codex` to register automatically. For other clients, add the printed MCP settings. Open a fresh session and look for `sky_delegate`.

In a Python project with `search.py` and `test_search.py`, try this request.

> Use Sky to fix the empty filter case. Allow changes only to `search.py`. Use `test_search.py` as a check input and run `python3 -B -m unittest test_search`. Show the diff and the result before applying anything.

Review the candidate even when checks pass. On Windows, transfer approved changes manually. If the connection drops, recover the original request by ID. [MCP request and recovery](docs/sky-rs-port.md#delegate-a-task-through-mcp) · [Диагностика и расход](docs/RUN-DIAGNOSTICS.ru.md)

## What the beta covers

See [release checks](docs/PLATFORMS.md) for all three native packages. In the 5.0.2 live SSH test, an Apple Silicon Mac delegated a task to Linux x64 using Docker and OmniRoute. The original project stayed unchanged. Headless ChatGPT and Google Cloud Vertex AI login passed offline tests. Live account consent and a live Oh My Pi subscription remain unverified.

## What did a solution cost?

The v5 results cover build 5.0.2 over SSH. Skybench used 19 tasks with repeats, giving 49 graded runs per series. The parent and both Codex profiles used Astra 6.3 high. Sky used Luna 6 high as the worker. Estimates use fixed API rates for both roles, including failed attempts and retries. Subscription bills were outside the study.

| Series | Accepted | Estimated cost per accepted solution |
| --- | ---: | ---: |
| v5 SSH · first | 47/49 | $0.037200† |
| v5 SSH · repeat | 44/49 | $0.033719 |
| 4.9.2 · local | 47/49 | $0.038021 |
| Codex Clean | 49/49 | $0.091398 |
| Codex Bloated | 49/49 | $0.100774 |

† The first series matched 4.9.2 at 47 passes. Its estimate is a lower bound under the study rates because one interrupted call had no usage report.

The repeat cost **11.32% less per accepted solution** than 4.9.2 and passed **three fewer runs**. Repricing all input without a cache discount puts v5 7.08% above 4.9.2. Neither series establishes consistent savings at equal quality.

[Study, rates and limitations](docs/RESEARCH.md) · [Результаты и методика](docs/RESEARCH.ru.md) · [Aggregate data](research/skybench-v5.json) · [Older studies and PDFs](docs/RESEARCH-ARCHIVE.md)

## Development

[Architecture](docs/ARCHITECTURE.ru.md) · [Build and contribute](docs/DEVELOPMENT.ru.md) · [Report a bug](https://github.com/teo-nex/Sky/issues/new?template=beta-bug.md) · [MPL 2.0](LICENSE)

To preview the [local site](site/), run `python3 -m http.server 8080 --bind 127.0.0.1 --directory site` from the repository root and open [localhost](http://127.0.0.1:8080/). [Design assets](docs/DESIGN.md)
