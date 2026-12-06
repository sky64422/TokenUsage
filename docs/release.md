# Release & In-App Updates

**Current tag:** v0.5.19 · **Product:** TokenUsage (`com.tokenusage.app`)

## How Publishing Works

In-app updates check `https://github.com/sky64422/TokenUsage/releases/latest/download/latest.json` for a higher semver, signed installer URL, and `.sig` signature.

1. Bump version in `package.json`, `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml` (+ `Cargo.lock`).
2. Commit and push `main`.
3. Build and publish a signed release:

```powershell
$env:TAURI_SIGNING_PRIVATE_KEY_PATH = "C:\dev\TokenUsage\tmp\updater.key"
npm run release:publish
```

Options: `--dry-run` (build + write `tmp/latest.json`), `--skip-build` (reuse existing bundle/`.sig`), `--notes "..."`. Run local release binary via `npm run run:exe`.

## Signing Keys

Private key lives locally at `tmp/updater.key` (gitignored); public key is embedded in `src-tauri/tauri.conf.json` (`plugins.updater.pubkey`). Regenerate with `npx tauri signer generate -w tmp/updater.key --ci -f`. Accepted env vars: `TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PATH`, or fallback `tmp/updater.key`.

## Client Behavior

- **Startup (release only):** checks and downloads updates in the background; marks badge ready (`클릭하여 재시작`).
- **Manual check:** Settings → 일반 → 앱 정보 (`btn-check-update`) or notch update card triggers `check_for_updates`.
- **`tauri dev`:** skips startup auto-check (`debug_assertions`).

## Pre-Release Verification

```text
npm test
npm run build
cd src-tauri && cargo clippy --all-targets -- -D warnings
npm run release:publish -- --dry-run
```

## Recent Releases

| Tag | Highlights |
|---|---|
| **v0.5.19** | Prompt pixel-only Liquid capture and real surrounding blur edges |
| **v0.5.18** | Monitor WGC screenshot-safe capture, smooth live Liquid drag, lower idle capture |
| **v0.5.17** | Liquid transparency, edge/hover stability, drag-release animation |
| **v0.5.16** | Liquid opacity controls clarity and frosted glass intensity |
| **v0.5.15** | Unified 3.8 Flash model naming, native hover tooltip fix |
| **v0.5.14** | In-notch update sparkle indicator and Quiet Luxury update card |
| **v0.5.13** | Antigravity Argon quota window and separate token ledger attribution |
| **v0.5.0–v0.5.6** | Recorded token details across all 4 providers, adaptive Liquid contrast, capture affinity fixes |
| **v0.4.0–v0.4.2** | Dark/Glass/Liquid themes, multi-monitor persistence, fixed settings tab heights |
| **v0.2.0–v0.3.8** | Concave edge notch, cross-monitor drag, AGY ConPTY quota, 3-tab settings, auto-fold/reveal |
