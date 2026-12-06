import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const root = path.resolve(import.meta.dirname, "..");
const failures = [];
const fail = (msg) => failures.push(msg);
const read = (rel) => fs.readFileSync(path.join(root, rel), "utf8");
const check = (cond, msg) => { if (!cond) fail(msg); };

function trackedFiles() {
  return execFileSync("git", ["ls-files"], { cwd: root, encoding: "utf8" })
    .split(/\r?\n/)
    .filter(Boolean);
}

function sourceFiles(dirs, exts) {
  const out = [];
  const walk = (dir) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (exts.some((ext) => entry.name.endsWith(ext))) out.push(path.relative(root, full).replace(/\\/g, "/"));
    }
  };
  for (const d of dirs) {
    const abs = path.join(root, d);
    if (fs.existsSync(abs)) walk(abs);
  }
  return out;
}

const files = trackedFiles();

for (const f of files) {
  check(!/(^|\/)updater\.key$|(^|\/)tmp\/updater\.key$/i.test(f), `Private updater key tracked: ${f}`);
  if (
    /\.(rs|ts|mjs|js|json|md|toml|yml|yaml|css|py)$/.test(f)
    && f !== "scripts/check-invariants.mjs"
    && f !== ".github/workflows/ci.yml"
  ) {
    const abs = path.join(root, f);
    if (fs.existsSync(abs)) {
      const text = fs.readFileSync(abs, "utf8");
      check(!/BEGIN [A-Z0-9 ]*PRIVATE KEY|rsign encrypted secret key/.test(text), `Private key material in ${f}`);
    }
  }
}

const pkgVersion = JSON.parse(read("package.json")).version;
const tauriVersion = JSON.parse(read("src-tauri/tauri.conf.json")).version;
const cargoMatch = read("src-tauri/Cargo.toml").match(/^version\s*=\s*"([^"]+)"/m);
const cargoVersion = cargoMatch?.[1];
check(
  pkgVersion && pkgVersion === tauriVersion && pkgVersion === cargoVersion,
  `Version mismatch: package.json=${pkgVersion}, tauri.conf.json=${tauriVersion}, Cargo.toml=${cargoVersion}`,
);

const rustTypes = read("src-tauri/src/domain/types.rs");
const tsTypes = read("src/ui/types.ts");
const providerCatalog = read("src/ui/provider-catalog.ts");

const rustProviders = [...(rustTypes.match(/pub enum ProviderId\s*\{([^}]+)\}/)?.[1] ?? "").matchAll(/^\s*([A-Z][A-Za-z0-9]*),/gm)]
  .map((m) => m[1].toLowerCase());
const tsProviders = [...(tsTypes.match(/PROVIDER_IDS[^=]*=\s*\[([^\]]+)\]/)?.[1] ?? "").matchAll(/"([a-z0-9_]+)"/g)]
  .map((m) => m[1]);
check(
  rustProviders.length > 0 && JSON.stringify(rustProviders) === JSON.stringify(tsProviders),
  `ProviderId mismatch: Rust=${JSON.stringify(rustProviders)} vs TS=${JSON.stringify(tsProviders)}`,
);
for (const id of rustProviders) {
  check(fs.existsSync(path.join(root, `src/assets/marks/${id}.svg`)), `Missing SVG mark for provider: ${id}`);
  check(new RegExp(`\\b${id}\\s*:`).test(providerCatalog), `Missing provider in provider-catalog.ts: ${id}`);
}

const rustThemes = [...(rustTypes.match(/pub enum AppTheme\s*\{([^}]+)\}/)?.[1] ?? "").matchAll(/^\s*([A-Z][A-Za-z0-9]*),/gm)]
  .map((m) => m[1].toLowerCase())
  .sort();
const tsThemes = [...(tsTypes.match(/export type AppTheme\s*=\s*([^;]+);/)?.[1] ?? "").matchAll(/"([a-z0-9_]+)"/g)]
  .map((m) => m[1])
  .sort();
check(
  rustThemes.length > 0 && JSON.stringify(rustThemes) === JSON.stringify(tsThemes),
  `AppTheme mismatch: Rust=${JSON.stringify(rustThemes)} vs TS=${JSON.stringify(tsThemes)}`,
);

const appSources = sourceFiles(["src", "src-tauri/src"], [".ts", ".rs"]);
for (const rel of appSources) {
  const text = read(rel);
  check(!/\btokscale\b|cloudcode-pa|\bPlanLimits\b/i.test(text), `Banned legacy quota source reference in ${rel}`);
  if (rel.startsWith("src/ui/") && !rel.endsWith(".test.ts")) {
    check(!/\b(setSize|setPosition|startDragging|LogicalSize|PhysicalSize)\b/.test(text), `Frontend must not resize/move native HWND directly in ${rel}`);
  }
  if (rel.endsWith(".rs") && rel !== "src-tauri/src/infrastructure/window_ctl.rs") {
    check(!/\bSetWindowRgn\b/.test(text), `Forbidden SetWindowRgn in ${rel}`);
  }
  const lines = text.split(/\r?\n/);
  let commentLines = 0;
  for (const line of lines) {
    const trimmed = line.trim();
    if (/^(\/\/|\/\*)\s*([=\-*#]{4,})/.test(trimmed)) {
      fail(`Section banner comment in ${rel}: ${trimmed.slice(0, 60)}`);
    }
    if (trimmed.startsWith("//") && !trimmed.startsWith("//!") && !trimmed.startsWith("/// <reference") && !trimmed.includes("eslint-disable")) {
      commentLines++;
    }
  }
  const codeLines = lines.filter((l) => l.trim().length > 0).length;
  if (codeLines >= 25 && commentLines / codeLines > 0.1) {
    fail(`Excessive comment density in ${rel}: ${commentLines}/${codeLines} (${Math.round((commentLines / codeLines) * 100)}%)`);
  }
}

const commands = read("src-tauri/src/commands.rs");
const commandLines = commands.split(/\r?\n/);
check(commandLines.length <= 240, `commands.rs exceeded thin-layer cap (${commandLines.length} > 240 lines)`);
check(!/\b(reqwest|rusqlite|std::fs|std::process)\b/.test(commands), "commands.rs must stay thin without direct I/O/HTTP/SQL/process imports");
const autostartFn = commands.match(/fn sync_os_autostart[\s\S]*?\n\}/)?.[0] ?? "";
check(
  autostartFn.includes("cfg!(debug_assertions)") && autostartFn.includes("should_enable_os_autostart"),
  "sync_os_autostart must guard OS enable behind cfg!(debug_assertions) via should_enable_os_autostart",
);
for (const rel of sourceFiles(["src-tauri/src"], [".rs"])) {
  if (rel !== "src-tauri/src/commands.rs") {
    check(!/\.autolaunch\(\)[\s\S]{0,80}\.enable\(/.test(read(rel)), `Direct autostart.enable() outside sync_os_autostart in ${rel}`);
  }
}

const windowCtl = read("src-tauri/src/infrastructure/window_ctl.rs");
check(
  windowCtl.includes("DWMWCP_DONOTROUND") && windowCtl.includes("set_shadow(false)"),
  "window_ctl.rs must enforce DWMWCP_DONOTROUND and set_shadow(false)",
);
const agy = read("src-tauri/src/infrastructure/providers/quota/agy.rs");
check(
  agy.includes('"--sandbox", "--print-timeout", "30s", "--print", "/usage"'),
  "agy.rs must invoke official CLI args: --sandbox --print-timeout 30s --print /usage",
);
const agyCli = read("src-tauri/src/infrastructure/providers/quota/agy_cli.rs");
check(
  agyCli.includes("AGY_CLI_DISABLE_AUTO_UPDATE") && agyCli.includes('"true"'),
  "agy_cli.rs must set AGY_CLI_DISABLE_AUTO_UPDATE=true",
);

const appCss = read("src/styles/app.css");
const tokensCss = read("src/styles/tokens.css");
const trackBlock = appCss.match(/\.track\s*\{([^}]+)\}/)?.[1] ?? "";
check(trackBlock.includes("height: 7px;") && trackBlock.includes("border-radius: 1px;"), ".track must preserve 7px height and 1px corners");
const trackFillBlock = appCss.match(/\.track-fill\s*\{([^}]+)\}/)?.[1] ?? "";
check(trackFillBlock.includes("border-radius: 1px;"), ".track-fill must preserve 1px corners");
const usageMetricsBlock = appCss.match(/\.usage-metrics\s*\{([^}]+)\}/)?.[1] ?? "";
check(usageMetricsBlock.includes("grid-template-columns: minmax(0, 1fr) 2.9em;"), ".usage-metrics must keep 1fr / 2.9em column grid");
check(tokensCss.includes("--usage-row-gap: var(--space-2);") && tokensCss.includes("--space-2: 8px;"), "tokens.css must keep --usage-row-gap at 8px");
const opacityFillBlock = appCss.match(/\.opacity-meter-fill\s*\{([^}]+)\}/)?.[1] ?? "";
check(
  opacityFillBlock.length > 0 && !/--accent|--primary|cyan/i.test(opacityFillBlock),
  ".opacity-meter-fill must remain neutral (no accent/cyan)",
);
for (const token of ["--muted-foreground", "--subtle-foreground", "--border", "--reset"]) {
  check(new RegExp(`${token}:[^;]*max\\(`).test(tokensCss), `tokens.css must preserve max(...) readability floor on ${token}`);
}

const settingsTs = read("src/ui/settings-panel.ts");
const tabLabels = [...settingsTs.matchAll(/class="tab-label">([^<]+)</g)].map((m) => m[1]);
check(JSON.stringify(tabLabels) === JSON.stringify(["모양", "서비스", "일반"]), `Settings tabs must be 모양/서비스/일반, got ${JSON.stringify(tabLabels)}`);
for (const label of [
  "설정", "불투명도", "노치 항상 표시", "마우스 올릴 때 상세 열기", "작업 중 강조 효과",
  "로그 복사", "종료", "표시", "숨김", "다크", "글라스", "리퀴드", "Windows 시작 시 실행", "버전",
]) {
  check(settingsTs.includes(label), `Missing standardized Korean settings label: ${label}`);
}
const headerIdx = settingsTs.indexOf('class="settings-header"');
const tabsIdx = settingsTs.indexOf('class="settings-tabs"');
const scrollIdx = settingsTs.indexOf('class="settings-scroll"');
check(headerIdx > -1 && tabsIdx > headerIdx && scrollIdx > tabsIdx, "Settings header and tabs must precede scrollable body");
check(!/refresh_secs|새로고침\s*간격|갱신\s*주기/i.test(settingsTs), "Settings must not expose a refresh interval control");

if (process.argv.includes("--check-docs")) {
  for (const f of files.filter((p) => p.endsWith(".md"))) {
    const abs = path.join(root, f);
    if (!fs.existsSync(abs)) continue;
    const text = fs.readFileSync(abs, "utf8");
    const dir = path.dirname(abs);
    for (const match of text.matchAll(/\[[^\]]*\]\(([^)#\s]+)(?:#[^)]*)?\)/g)) {
      const target = match[1];
      if (/^(https?:|mailto:|data:)/i.test(target)) continue;
      const resolved = path.resolve(dir, target);
      check(fs.existsSync(resolved), `Broken relative markdown link in ${f}: ${target}`);
    }
  }
}

if (failures.length > 0) {
  console.error("Invariant check failed:");
  for (const f of failures) console.error(`  - ${f}`);
  process.exit(1);
}
console.log("OK: all repository invariants passed");
