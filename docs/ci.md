# Sky CI on owned machines

See the [Sky 6 release](https://github.com/teo-nex/Sky/releases/tag/v0.1.0-beta.6.0.0) and [platform checks](PLATFORMS.md). Before choosing a base, check that the integration head contains the release tag. The [development guide](DEVELOPMENT.ru.md) gives the command.

## Integration workflow

`dev/main` is the integration branch. Feature PRs target `dev/main`. The
pre-release PR targets `main` from `dev/main` after the three platform
statuses have passed for its head SHA. Feature-branch pushes do not queue
native builds. The hosted workflows are available for explicit use.

The coordinator runs on the macOS user account. Its periodic launchd job reads
the head of `dev/main` from GitHub, fetches that exact SHA and sends the same Git
archive to Linux x86_64, Windows x86_64 and macOS arm64. GitHub displays the
aggregate commit status `ci/sky` and one status per platform. The scheduler
runs only one matrix at a time and uses the latest integration head on its
next poll. Access to the GitHub account stays on the coordinator.

Each runner uses the repository lockfile and the standalone features, runs the
Rust tests, checks hooks, skill registration and telemetry controls in temporary
profiles, builds the native archive and verifies installation. The installed
smoke exercises doctor, Codex MCP registration, project policy, delegation and
cancellation against a loopback model fixture. macOS uses the native sandbox.
Windows and Linux use a pinned local Docker image with Python. Each run stores
the source SHA, logs, receipts, and SHA-256 of the archives in the configured
state directory.

## Operator commands

Run `python3 -I scripts/ci/coordinator.py --config /path/to/config.json` for the
current integration head. Use `--ref <40-character SHA>` for a commit you have
reviewed and `--retry` to re-run failed lanes while keeping their previous
evidence. The coordinator trusts code integrated into `dev/main`. Arbitrary
unreviewed PRs are outside the automatic queue.

The configuration has `git`, `gh`, and `state` paths and a `lanes` table keyed
by `linux-x86_64`, `windows-x86_64` and `macos-arm64`. Each lane has `python`,
`cargo`, a jobs `root` and a shared Cargo `target`. SSH lanes also contain a
preconfigured noninteractive SSH argument list. Windows and Linux provide a
cached Docker `image` by immutable ID. The macOS lane uses local paths. Python
3.12 or later and native Rust toolchains are required.
