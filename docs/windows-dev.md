# Windows Development

Companion to [ARCHITECTURE.md](./ARCHITECTURE.md), [PRODUCT.md](../PRODUCT.md), and [DESIGN.md](../DESIGN.md).

## Prerequisites

1. MSVC Build Tools (Desktop development with C++)
2. Rust (`stable-x86_64-pc-windows-msvc`)
3. Node.js 18+ and WebView2 (Windows 11 default)
4. Optional: Claude / Codex / Grok / AGY CLIs logged in for live vendor quota

## Daily Commands

```powershell
cd C:\dev\TokenUsage
npm install
npm run tauri dev
npm test
npm run build
```

## Runtime Notes

- **Autostart:** OS `HKCU\...\Run` is enabled only by release builds (`sync_os_autostart`); debug builds may only disable a stale entry.
- **AGY quota reads:** spawn with `AGY_CLI_DISABLE_AUTO_UPDATE=true` so background polls never trigger CLI self-updates.
- **WGC capture:** default in debug and release builds. Debug builds accept `TOKENUSAGE_WGC_PREVIEW=0` (legacy GDI comparison), `TOKENUSAGE_WGC_BORDERLESS_PREVIEW=0` (keep OS border), and `TOKENUSAGE_CAPTURE_DEBUG=1` (bounded log in `%LOCALAPPDATA%/TokenUsage/logs/capture-debug.log`). Release builds ignore preview overrides.
- **Updater signing:** local key at `tmp/updater.key` (gitignored); dry-run via:
  ```powershell
  $env:TAURI_SIGNING_PRIVATE_KEY_PATH = "C:\dev\TokenUsage\tmp\updater.key"
  npm run release:publish -- --dry-run
  ```
- **Isolated preview:** use a separate Tauri config (`{"identifier":"com.tokenusage.notch-preview"}`) with `TOKENUSAGE_SKIP_DIRECT_QUOTA=1` and a separate `WEBVIEW2_USER_DATA_FOLDER` so testing never modifies installed preferences. Close the preview before rebuilding Rust.
