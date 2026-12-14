---
name: Sky beta bug
about: Report an installation, MCP or task failure
---

## Environment

- Sky version (`sky-rs --version`), or release tag and archive name if installation failed
- OS and architecture
- MCP client and version, if the failure involved an agent
- Check engine, if used (macOS native sandbox, Docker, Podman or host)
- Provider type and worker model, if relevant
- For SSH, both Sky versions, controller and runner operating systems, model location and the failing step of `remote-check`, if any

## Reproduction

Give the command or MCP tool name, a small shareable example, what you expected and what actually happened. Include the exact error, exit code or terminal `state`. For a task failure, mention whether a candidate was returned and which check failed. For an installation failure, say which step last succeeded.

For a cost report, separate parent and worker totals. Include input, cached input, output, attempts and missing counters if available. [How to read usage](https://github.com/teo-nex/Sky/blob/main/docs/RUN-DIAGNOSTICS.ru.md)

This issue is public. Review snippets from `doctor`, the receipt or the log before posting. Remove credentials, hostnames, private paths, prompts and project contents. Do not upload entire logs, OAuth links or SSH configuration.
