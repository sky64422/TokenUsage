# Testing & Verification

| Layer | Command | Coverage |
| --- | --- | --- |
| Unit & integration | `npm test` | Vitest (`src/ui/*.test.ts`), Rust unit (`cargo test --lib`), `risk_scenarios`, `notch`, `liquid_frames`. |
| Browser UI | `npm run test:ui` | Nine Playwright/Edge fixture checks via `scripts/ui-check.py` (settings height, detail layout, quota states, rings, tracks, Liquid edges, token details, display updates, theme geometry). |
| Build | `npm run build` | TypeScript typecheck (`tsc`) + Vite production bundle. |
| Coverage | `npm run test:coverage` | `cargo tarpaulin` via `scripts/coverage.sh` (business logic gate). |

## Environment

- `TOKENUSAGE_SKIP_DIRECT_QUOTA=1` skips direct vendor HTTP/CLI reads (risk tests set this automatically).
- `npm run test:ui` requires Python Playwright, Pillow, and Microsoft Edge; it starts a private Vite server on port `1420`.

## Manual Pre-Release Checks (Windows)

- **Low opacity (35–50%):** meta/reset/labels remain readable; meter fill stays neutral.
- **Settings height:** open after a short quota detail; all three tabs (`모양`, `서비스`, `일반`) keep one shared height (`python scripts/settings-smoke.py`).
- **Themes:** Dark / Glass / Liquid switch cleanly; Liquid WGC excludes only the notch HWND without changing screenshot visibility.
- **Autostart (release only):** Run key points to installed exe, never `target\debug`.
- **Updater:** older signed install detects and applies newer GitHub `latest.json`.
