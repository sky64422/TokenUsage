# Provider Architecture & Integration Guide

## Core Guardrails

- **Vendor quota only:** official OAuth endpoints or official installed CLI (`agy`). Never estimate quota from JSONL logs, chat transcripts, tokscale, or web scraping.
- **Fixed 5s poll:** `RefreshPolicy::DEFAULT_REFRESH_SECS` (5s); persisted `refresh_secs` is ignored.
- **Two dimensions:** `ProviderSnapshot` (vendor quota %) and `ProviderActivity` (live working state: `Running` / `Recent` / `Idle` / `Unknown`). Activity never modifies quota %.

## Quota Adapters (`src-tauri/src/infrastructure/providers/quota/`)

| ID | Method | Auth / Command | Endpoint / Source | Windows |
|---|---|---|---|---|
| `claude` | OAuth HTTPS | `~/.claude/.credentials.json` (+ refresh) | `api.anthropic.com/api/oauth/usage` | `5h`, `Week` (incl. Opus/Sonnet buckets) |
| `codex` | OAuth HTTPS | `~/.codex/auth.json` (+ refresh) | `chatgpt.com/backend-api/wham/usage` | `5h`, `Week`, or Free `30d` |
| `grok` | OAuth HTTPS | `~/.grok/auth.json` (+ OIDC refresh) | `cli-chat-proxy.grok.com/v1/billing?format=credits` | `Week` primary pool only (ignore `productUsage`; omitted % stays unknown) |
| `agy` | Official CLI (ConPTY) | Installed `agy` (`AGY_CLI_DISABLE_AUTO_UPDATE=true`) | `agy --sandbox --print-timeout 30s --print /usage` | `5h` & `Week` grouped (`Gemini`, `Claude`, etc.) |

- **AGY cache:** disk cache at `dirs::cache_dir()/TokenUsage/quota-cache/agy_snapshot.json` gives 0ms cold start; background completion triggers `poll::notify_refresh()`. First-run pending state returns `SnapshotStatus::Ok` with empty windows (no false `!` badge).

## Recorded Token Details (`infrastructure/token_usage/`)

Bounded background workers index exact numeric/model metadata (never conversation content) for Codex, AGY, Claude, and Grok to populate Today / Yesterday / Calendar-Month summaries, daily bars, and main-bar model-share shading:

| Provider | Source | Notes |
|---|---|---|
| Codex | `sessions/**/*.jsonl` | Cumulative-delta & fork deduplication; input includes cache, output includes reasoning. |
| AGY | `antigravity*/brain/*/.system_generated/logs/transcript.jsonl` + optional `tokenusage-models.jsonl` | Inclusive input = input + cache-read; ignore `transcript_full.jsonl`. Opt-in model hook: `python scripts/install-agy-token-hook.py`. |
| Claude | `projects/**/*.jsonl` | Deduplicate by response ID; inclusive input = input + cache-read + cache-write; ignore nested/synthetic entries. |
| Grok | `sessions/**/updates.jsonl` | Exact per-model turn maps; atomic replacement on corrected turns; ignore capacity/event mirrors. |

Per-pass budgets per provider: ≤512 discovery entries, ≤8 MiB read (≤1 MiB/file), ≤64 files, ≤4096 tracked files, ≤100,000 retained records, ≤8 MiB retained incomplete-line buffers. Retention covers current month + preceding 7 days. Preview mode disables live reads.

## Activity Monitoring (`infrastructure/activity/`)

2s background loop sampling Claude projects, Codex sessions, Grok `events.jsonl` (`turn_started`/`turn_ended`, invalidating Grok quota cache on completion), and AGY transcript mtimes. Emits `provider-activity` on state changes.

## Status Degradation

- `Ok` (with windows): colored ring + %; detail bars + countdown.
- `Ok` (empty windows): quiet track + `—` (pending AGY read, no warning badge).
- `Degraded`: last known % + amber `!` badge.
- `AuthRequired` / `Unavailable`: empty track + `!` badge + short status hint.

## Adding a Provider

Add `ProviderId` in Rust (`domain/types.rs`) and TS (`src/ui/types.ts`), SVG mark in `src/assets/marks/`, adapter in `providers/quota/`, register in `quota::fetch()`, wire activity detection, add tests, and run `npm test && npm run build`.
