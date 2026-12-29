# Platform support

## Sky 6.0.0

[6.0.0 downloads](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.6.0.0) · [6.0.0 platform checks and checksums](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.6.0.0/QUALIFICATION.json) · [SSH setup](SKY-5-REMOTE.ru.md)

The [Antigravity CLI worker](ANTIGRAVITY-TEST.ru.md) is experimental. Windows x64 supports built-in file checks, Docker Desktop and [Docker in WSL2](sky-rs-port.md#docker-in-wsl2). The Windows test exercises CLI and MCP with a simulated executable. The offline macOS arm64 test exercises local CLI and MCP tasks with a simulated `agy` process and the native macOS sandbox. Live sign-in, model availability and billing depend on the account and remain unverified. See the linked qualification record for checks outside the platform matrix.

## Previous release 5.0.3

[Builds](https://github.com/teo-nex/Sky/actions/runs/49309752551) and [qualification](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.5.0.3/QUALIFICATION.json) for the first experimental Antigravity worker.

## Previous release 5.0.2

The [5.0.2 qualification record](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.5.0.2/QUALIFICATION.json) links the [three builds](https://github.com/teo-nex/Sky/actions/runs/49277199666) to source `0c93cf2`. Test counts below use the standalone Rust client feature set. Each installed archive also completed three direct and three MCP tasks using an offline model fixture.

| Archive | Local checks | Rust passed / ignored | Applying a reviewed candidate |
| --- | --- | ---: | --- |
| macOS arm64 | Native sandbox | 682 / 7 | Local CLI `run --apply` available |
| Linux x86-64 | Docker or Podman with a pinned image | 646 / 5 | Local CLI `run --apply` available |
| Windows x86-64 | Docker Desktop in Linux container mode | 584 / 0 | Manual transfer |

All three platforms passed upgrade and rollback checks with 4.9, 4.9.1 and 4.9.2. Install the new version separately and keep the previous MCP settings for rollback. The release includes no Linux arm64 archive.

**Live SSH test.** A Mac on Apple Silicon used the local MCP server and OmniRoute to delegate a Python parser task to a Linux x64 runner with Docker. The candidate passed and the server project stayed unchanged. Use matching builds. The test only covers this SSH combination. Review remote candidates on the runner before transferring changes.

**Offline coverage.** Fixtures covered server-side model access, profile rotation, policy pinning, status, cancellation, receipt recovery and headless login. Live ChatGPT and Google OAuth consent and a live OMP subscription remain unverified. [SSH walkthrough](sky-rs-port.md#ssh-and-model-access) · [Cost and quality study](RESEARCH.md)

## Sky Beta 4.9.2

macOS on Apple Silicon uses the native sandbox. Linux x64 supports Docker and Podman with a pinned image. Windows x64 uses Docker Desktop in Linux container mode. Review the candidate before applying changes. Linux and macOS support CLI `run --apply`. Windows requires manual transfer. Each native archive includes its executable, the SHA-256 checksum and the source commit. [4.9.2 release assets](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.4.9.2) · [4.9.2 installation](https://github.com/teo-nex/Sky/blob/v0.1.0-beta.4.9.2/docs/sky-rs-port.md)

## Qualification of Sky Beta 4.8.9

Each archive contains the native `sky-rs` executable, its SHA-256 and the source commit. Install into a new directory. Python or other language runtimes belong to the projects whose checks use them. [Release packages and checksums](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.4.8.9) · [Инструкция на русском](QUICKSTART.ru.md) · [CLI reference](sky-rs-port.md)

| Released platform | Where project checks run | How to use the verified changes | Passed / ignored tests |
| --- | --- | --- | ---: |
| macOS Apple Silicon | Native macOS sandbox by default | Review the candidate. CLI `run --apply` is available. | 720 / 7 |
| Windows x64 | Linux containers in Docker Desktop | Review the candidate and transfer changes manually. | 620 / 1 |
| Linux x64 | Local Docker or Podman with a pinned Linux image. Qualification used Docker. | Review the candidate. CLI `run --apply` is available. | 676 / 6 |

The three release packages passed clean installation, `doctor`, Codex MCP registration, delegation and cancellation with a loopback model fixture. The separate four-way model comparison used Linux workspaces. [Qualification by platform](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.4.8.9/QUALIFICATION.json) · [Skybench report](https://github.com/teo-nex/Sky/releases/download/v0.1.0-beta.4.8.9/BENCHMARK.ru.md)

In 4.8.9 on Windows, Docker checks could reject long file names or projects with many subdirectories. Cancellation during workspace preparation could also race with the first provider request. Follow the deferred Windows changes in [PR #59](https://github.com/teo-nex/Sky/pull/59).

## Historical research runtimes

| Platform | Confirmed implementation | Validation scope | Limits |
| --- | --- | --- | --- |
| macOS | Original research execution runtime | Historical separately pinned studies | Frozen historical outcomes are not replaced by newer implementations |
| Linux | Native ELF agent, Python runtime, Linux OCI executor | Native boundary tests, actual SSH/OCI synthetic qualification and separately registered live paired work | Dedicated operator-configured environment; no broad distribution claim |
| Windows | Native PE agent and Python 3.13 runtime | Native file/contract tests, actual OCI tests and separately registered paired work | Linux OCI through existing Docker Desktop; not native Windows isolation |

The older closed beta combined the Linux and Windows adaptations in the Python distribution. Its installation guide and acceptance records apply to that generation. [Native build provenance](RESEARCH-NATIVE-v351.ru.md) · [Historical beta guide](../beta/README.en.md) · [Historical acceptance](CLOSED-BETA.md)

New stability fixes are qualified outside frozen study runtimes. A historical failed outcome remains a failed or unobserved outcome, even when later diagnostics pass. Container cleanup is checked against actual resource state rather than relying only on a helper success flag.

### Research runner setup

Workspaces and operations are restricted by explicit contracts. Private grading stays on the parent. Gateway credentials remain on the parent and are not sent to remote workers. Existing network, SSH and daemon security settings are not modified by the research runner.

Historical research runtimes use host-specific paths. The earlier Python distribution used an installation-relative runtime with a Python, Docker and local gateway environment. [Historical beta guide](../beta/README.en.md)
