---
name: sky-doctor
description: Diagnose Sky installation, hooks, missing worker receipts and telemetry delivery without starting a model call.
---
Check sky-rs --version, verify and doctor on the intended prefix. In a new Codex session check MCP registration, hook trust in /hooks and skill status separately. Never silently change trust.
Use telemetry status for opt-out and last delivery, preview for eligible receipts and telemetry diagnose --days 7 for local error codes and attempt coverage. Local totals include offline periods. A zero attempt count differs from missing data. Keep raw logs, keys, prompts and paths private. Recover a lost reply using sky_result with the original project and ID.
