import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  meterFillPct, opacityStepIndex, opacityTicksHtml, opacityToPct,
  OPACITY_MAX_PCT, OPACITY_MIN_PCT, OPACITY_STEP_PCT, pctToOpacity, snapOpacityPct,
} from "./opacity";
import type { AppSettings, AppTheme, ProviderId } from "./types";
import { PROVIDER_IDS } from "./types";
import { PROVIDER_CATALOG } from "./provider-catalog";
import {
  createUpdateController, UPDATE_CHECKING, UPDATE_DOWNLOADING, UPDATE_FAILED,
  UPDATE_READY, UPDATE_RESTARTING, type UpdateState,
} from "./update-controller";
export type { UpdatePhase, UpdateInfo, DownloadProgress } from "./update-controller";

export const SETTINGS_PANEL_HEIGHT = 440;
const PROVIDER_VISIBLE = "표시", PROVIDER_HIDDEN = "숨김";
const PROVIDER_MINIMUM = "최소 1개 서비스를 표시해야 합니다";
const UPDATE_CHECK = "업데이트 확인", UPDATE_RESTART = "재시작하여 적용";
const DIAG_LABELS = { idle: "로그 복사", loading: "복사 중…", done: "복사됨", error: "복사 실패" } as const;

const toggleRow = (id: string, title: string, hint = "") =>
  `<label class="settings-group-row" for="${id}"${hint ? ` title="${hint}"` : ""}><span class="settings-group-title">${title}</span><input type="checkbox" id="${id}" class="settings-switch-input" /><span class="settings-switch" aria-hidden="true"></span></label>`;

const providerCard = (id: ProviderId, enabled: boolean) => {
  const { label, mark } = PROVIDER_CATALOG[id];
  return `<button type="button" class="provider-card-btn ${enabled ? "on" : "off"}" data-provider="${id}" aria-pressed="${enabled}" title="${label}"><div class="provider-card-top"><img src="${mark}" class="provider-card-icon" alt="" draggable="false" /><span class="provider-status-badge">${enabled ? PROVIDER_VISIBLE : PROVIDER_HIDDEN}</span></div><span class="provider-card-name">${label}</span></button>`;
};

export function mountSettingsPanel(
  root: HTMLElement,
  settings: AppSettings,
  handlers: {
    onTheme?: (theme: AppTheme) => void | Promise<void>;
    onAutostart: (v: boolean) => void | Promise<void>;
    onHoverDetail: (v: boolean) => void | Promise<void>;
    onAlwaysShowNotch?: (v: boolean) => void | Promise<void>;
    onShowAnimation?: (v: boolean) => void | Promise<void>;
    onOpacityChange: (o: number) => void;
    onProviderEnabled: (id: ProviderId, enabled: boolean) => void | Promise<void>;
    onClose?: () => void;
    onDiagnostics: () => void | Promise<void>;
    onQuit: () => void;
    onTabChange?: () => void;
  },
  appVersion = "",
) {
  let visible = false;
  const versionStr = appVersion ? `v${appVersion.replace(/^v/i, "")}` : "v0.0.0";
  const safeVersion = versionStr.replace(/[&<>"']/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", "\"": "&quot;", "'": "&#39;" }[c]!));
  const initialPct = opacityToPct(settings.opacity);

  root.innerHTML = `<div class="settings" id="settings-sheet">
    <div class="settings-header"><div class="settings-title-group"><span class="settings-title">설정</span></div>
      <button type="button" class="settings-close-btn" id="btn-close-settings" aria-label="설정 닫기" title="설정 닫기">
        <svg width="12" height="12" viewBox="0 0 12 12" fill="none" aria-hidden="true"><path d="M2.5 2.5l7 7M9.5 2.5l-7 7" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>
      </button></div>
    <div class="settings-tabs" role="tablist" aria-label="설정 탭">
      <button type="button" class="settings-tab-btn is-active" id="tab-btn-appearance" role="tab" aria-selected="true" aria-controls="tab-panel-appearance">
        <svg class="tab-icon" width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M2 5h3m3 0h6M2 11h6m3 0h3" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/><circle cx="6.5" cy="5" r="1.5" stroke="currentColor" stroke-width="1.5"/><circle cx="9.5" cy="11" r="1.5" stroke="currentColor" stroke-width="1.5"/></svg><span class="tab-label">모양</span></button>
      <button type="button" class="settings-tab-btn" id="tab-btn-models" role="tab" aria-selected="false" aria-controls="tab-panel-models">
        <svg class="tab-icon" width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M8 2.5L2 6l6 3.5L14 6 8 2.5z" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round"/><path d="M2 9.5l6 3.5 6-3.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg><span class="tab-label">서비스</span></button>
      <button type="button" class="settings-tab-btn" id="tab-btn-general" role="tab" aria-selected="false" aria-controls="tab-panel-general">
        <svg class="tab-icon" width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true"><circle cx="8" cy="8" r="2.5" stroke="currentColor" stroke-width="1.5"/><path d="M8 1.5v1.8m0 9.4v1.8m6.5-6.5h-1.8m-9.4 0H1.5m11.1-4.6l-1.3 1.3m-6.6 6.6l-1.3 1.3m9.2 0l-1.3-1.3m-6.6-6.6l-1.3-1.3" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg><span class="tab-label">일반</span></button>
    </div>
    <div class="settings-scroll">
      <div class="settings-tab-panel" id="tab-panel-appearance" role="tabpanel" aria-labelledby="tab-btn-appearance">
        <div class="settings-section"><span class="settings-label">테마</span>
          <div class="settings-theme-picker" role="group" aria-label="테마">
            <button type="button" class="settings-theme-option" data-theme-option="dark" aria-pressed="false"><span class="theme-swatch theme-swatch-dark" aria-hidden="true"></span>다크</button>
            <button type="button" class="settings-theme-option" data-theme-option="glass" aria-pressed="false"><span class="theme-swatch theme-swatch-glass" aria-hidden="true"></span>글라스</button>
            <button type="button" class="settings-theme-option" data-theme-option="liquid" aria-pressed="true"><span class="theme-swatch theme-swatch-liquid" aria-hidden="true"></span>리퀴드</button>
          </div></div>
        <div class="settings-section"><span class="settings-label">불투명도</span>
          <div class="settings-card opacity-card">
            <div class="opacity-meter" style="--opacity-fill: ${meterFillPct(initialPct)}%"><div class="opacity-meter-fill" aria-hidden="true"></div><div class="opacity-meter-ticks" aria-hidden="true">${opacityTicksHtml()}</div>
              <input type="range" id="opacity-range" class="opacity-meter-input" min="${OPACITY_MIN_PCT}" max="${OPACITY_MAX_PCT}" step="${OPACITY_STEP_PCT}" value="${initialPct}" aria-label="불투명도" /></div>
            <span class="opacity-value" id="opacity-val">${initialPct}%</span>
          </div></div>
        <div class="settings-section"><span class="settings-label">화면 표시</span><div class="settings-group">
          ${toggleRow("always-show", "노치 항상 표시", "마우스가 벗어나도 가장자리에 노치를 유지합니다")}
          ${toggleRow("hover-detail", "마우스 올릴 때 상세 열기", "클릭하지 않아도 마우스를 올리면 상세 사용량을 표시합니다")}
        </div></div>
        <div class="settings-section"><span class="settings-label">애니메이션</span><div class="settings-group">
          ${toggleRow("show-animation", "작업 중 강조 효과", "작업 진행 중 궤도 회전 및 아이콘 발광 효과를 표시합니다")}
        </div></div>
      </div>
      <div class="settings-tab-panel" id="tab-panel-models" role="tabpanel" aria-labelledby="tab-btn-models" hidden>
        <div class="settings-section"><span class="settings-label">표시할 모델</span>
          <div class="provider-grid" role="group" aria-label="표시할 모델">${PROVIDER_IDS.map(id => providerCard(id, settings[id].enabled !== false)).join("")}</div></div>
      </div>
      <div class="settings-tab-panel" id="tab-panel-general" role="tabpanel" aria-labelledby="tab-btn-general" hidden>
        <div class="settings-section"><span class="settings-label">시스템</span><div class="settings-group">${toggleRow("autostart", "Windows 시작 시 실행")}</div></div>
        <div class="settings-section"><span class="settings-label">앱 정보</span><div class="settings-group"><div class="settings-group-row is-static">
          <span class="settings-group-title">버전</span><div class="settings-version-inline">
            <span class="settings-update-status" id="update-status" role="status"></span>
            <button type="button" class="settings-update-btn" id="btn-check-update" title="${UPDATE_CHECK}" aria-label="${UPDATE_CHECK}">
              <span class="update-icon-wrap" aria-hidden="true">
                <svg class="update-icon update-icon-reload" width="13" height="13" viewBox="0 0 16 16" fill="none"><path d="M14 8a6 6 0 1 1-1.76-4.24L14 5.5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/><path d="M14 2v3.5h-3.5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>
                <svg class="update-icon update-icon-check" width="13" height="13" viewBox="0 0 16 16" fill="none"><path d="M3.5 8.5L6.5 11.5L12.5 4.5" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>
                <svg class="update-icon update-icon-restart" width="13" height="13" viewBox="0 0 16 16" fill="none"><path d="M8 2.5v7m0 0l-3-3m3 3l3-3M3.5 13.5h9" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>
              </span><span class="sr-only update-label">${UPDATE_CHECK}</span></button>
            <span class="settings-version-badge" title="${safeVersion}">${safeVersion}</span>
          </div></div></div></div>
        <div class="settings-action-row is-footer">
          <button type="button" class="settings-pill-action" id="btn-diag" title="문제 해결을 위한 진단 로그 복사" aria-label="진단 로그 복사">
            <span class="diag-icon-wrap" aria-hidden="true">
              <svg class="diag-copy-icon" width="13" height="13" viewBox="0 0 16 16" fill="none"><rect x="5" y="5" width="8" height="8" rx="1.5" stroke="currentColor" stroke-width="1.5"/><path d="M3.5 10.5H3a1.5 1.5 0 0 1-1.5-1.5V3a1.5 1.5 0 0 1 1.5-1.5h6a1.5 1.5 0 0 1 1.5 1.5v0.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>
              <svg class="diag-check-icon" width="13" height="13" viewBox="0 0 16 16" fill="none"><path d="M3.5 8.5L6.5 11.5L12.5 4.5" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>
            </span><span class="diag-label-wrap" aria-hidden="true"><span class="diag-text diag-text-idle">로그 복사</span><span class="diag-text diag-text-copied">복사됨</span></span></button>
          <button type="button" class="settings-pill-action is-quit" id="btn-quit" title="TokenUsage 종료" aria-label="TokenUsage 종료">
            <span class="quit-progress" aria-hidden="true"></span><span class="quit-icon-wrap" aria-hidden="true">
              <svg class="quit-icon" width="13.5" height="13.5" viewBox="0 0 16 16" fill="none"><path d="M8 2v5.5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/><path d="M11.8 4.3a5.2 5.2 0 1 1-7.6 0" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/></svg>
            </span><span class="quit-label-wrap" aria-hidden="true"><span class="quit-text quit-text-idle">종료</span><span class="quit-text quit-text-confirm">정말 종료할까요?</span></span></button>
        </div></div>
    </div></div>`;

  const q = <T extends HTMLElement>(s: string) => root.querySelector<T>(s)!;
  const sheet = q("#settings-sheet");
  const scrollEl = q(".settings-scroll"), headerEl = q(".settings-header"), tabsEl = q(".settings-tabs");
  const tabPanelEls = [...root.querySelectorAll<HTMLElement>(".settings-tab-panel")];
  const tabs: Array<[string, HTMLButtonElement, HTMLElement]> = [
    ["appearance", q("#tab-btn-appearance"), q("#tab-panel-appearance")],
    ["models", q("#tab-btn-models"), q("#tab-panel-models")],
    ["general", q("#tab-btn-general"), q("#tab-panel-general")],
  ];
  const switchTab = (target: string) => {
    tabs.forEach(([key, btn, panel], idx) => {
      const active = key === target;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-selected", String(active));
      btn.tabIndex = active ? 0 : -1;
      panel.hidden = !active;
      if (active) tabsEl.style.setProperty("--active-tab", String(idx));
    });
    scrollEl.scrollTop = 0;
    handlers.onTabChange?.();
  };
  tabs.forEach(([key, btn]) => btn.addEventListener("click", () => switchTab(key)));
  switchTab("appearance");

  let activeTheme: AppTheme = settings.theme ?? "liquid", themeSaving = false;
  const themePicker = q(".settings-theme-picker");
  const themeButtons = root.querySelectorAll<HTMLButtonElement>("[data-theme-option]");
  const paintTheme = () => {
    themePicker.setAttribute("aria-busy", String(themeSaving));
    themeButtons.forEach(b => {
      b.setAttribute("aria-pressed", String(b.dataset.themeOption === activeTheme));
      b.disabled = themeSaving || !handlers.onTheme;
    });
  };
  themeButtons.forEach(b => b.addEventListener("click", async () => {
    const next = b.dataset.themeOption as AppTheme;
    if (themeSaving || next === activeTheme || !handlers.onTheme) return;
    const prev = activeTheme;
    activeTheme = next; themeSaving = true; paintTheme();
    try { await handlers.onTheme(next); }
    catch (err) { activeTheme = prev; console.error("Theme save failed", err); }
    finally { themeSaving = false; paintTheme(); }
  }));
  paintTheme();

  const opacityRange = q<HTMLInputElement>("#opacity-range");
  const opacityVal = q("#opacity-val"), opacityMeter = q(".opacity-meter");
  const opacityTicks = [...opacityMeter.querySelectorAll<HTMLElement>(".opacity-tick")];
  let lastOpacitySnapped = -1;
  const paintOpacity = (pct: number, notify = true) => {
    const snapped = snapOpacityPct(pct);
    if (snapped === lastOpacitySnapped) return;
    lastOpacitySnapped = snapped;
    const step = opacityStepIndex(snapped);
    opacityRange.value = String(snapped);
    opacityVal.textContent = `${snapped}%`;
    opacityMeter.style.setProperty("--opacity-fill", `${meterFillPct(snapped)}%`);
    opacityMeter.dataset.step = String(step);
    opacityTicks.forEach((tick, i) => {
      tick.classList.toggle("is-on", i < step);
      tick.classList.toggle("is-current", i === step - 1 && step > 0);
    });
    if (notify) handlers.onOpacityChange(pctToOpacity(snapped));
  };
  paintOpacity(initialPct, false);
  const onOpacity = () => paintOpacity(Number(opacityRange.value));
  opacityRange.addEventListener("input", onOpacity);
  opacityRange.addEventListener("change", onOpacity);

  function bindToggle(id: string, initial: boolean, save?: (value: boolean) => void | Promise<void>) {
    const input = q<HTMLInputElement>(`#${id}`);
    const row = input.closest<HTMLElement>(".settings-group-row")!;
    input.checked = initial;
    input.disabled = !save;
    input.addEventListener("change", async () => {
      const prev = !input.checked;
      input.disabled = true; row.dataset.saveState = "saving"; row.setAttribute("aria-busy", "true");
      try { await save!(input.checked); row.dataset.saveState = "saved"; }
      catch (err) { input.checked = prev; row.dataset.saveState = "restored"; console.error(`${id} save failed`, err); }
      finally { input.disabled = false; row.setAttribute("aria-busy", "false"); }
    });
  }
  bindToggle("always-show", Boolean(settings.always_show_notch), handlers.onAlwaysShowNotch);
  bindToggle("autostart", settings.autostart, handlers.onAutostart);
  bindToggle("hover-detail", Boolean(settings.hover_detail), handlers.onHoverDetail);
  bindToggle("show-animation", settings.show_orbit !== false || settings.show_icon_glow !== false,
    handlers.onShowAnimation ? async v => { await handlers.onShowAnimation!(v); } : undefined);

  const updateBtn = q<HTMLButtonElement>("#btn-check-update");
  const updateStatus = q("#update-status");
  function paintUpdateUi({ phase, version, hint, busy, error, checked }: UpdateState) {
    updateBtn.disabled = busy || phase === "downloading";
    updateBtn.classList.toggle("busy", busy);
    updateBtn.classList.toggle("update-available", phase !== "idle");
    updateBtn.classList.toggle("update-downloading", phase === "downloading");
    updateBtn.classList.toggle("update-ready", phase === "ready");
    const feedback = busy || phase === "downloading" ? "loading" : error ? "error" : phase === "ready" || checked ? "done" : "idle";
    updateBtn.dataset.feedback = feedback;
    updateBtn.setAttribute("aria-busy", String(feedback === "loading"));
    const title = phase === "ready" && version ? `${version} 설치를 위해 재시작`
      : phase === "downloading" && version ? `${version} 다운로드 중…`
        : busy ? "업데이트 확인 중…" : UPDATE_CHECK;
    const text = error ? UPDATE_FAILED
      : phase === "ready" && version ? UPDATE_READY
        : phase === "downloading" && version ? (hint || UPDATE_DOWNLOADING)
          : busy ? (hint || UPDATE_CHECKING) : hint;
    updateStatus.classList.toggle("is-ready", !error && phase === "ready" && Boolean(version));
    updateStatus.classList.toggle("is-error", Boolean(error));
    updateStatus.title = error || title;
    updateStatus.textContent = text;
    const labelEl = updateBtn.querySelector(".update-label");
    if (labelEl) {
      labelEl.textContent = busy ? (phase === "ready" ? UPDATE_RESTARTING : UPDATE_CHECKING)
        : phase === "ready" ? UPDATE_RESTART : phase === "downloading" ? UPDATE_DOWNLOADING : UPDATE_CHECK;
    }
    updateBtn.title = title;
    updateBtn.setAttribute("aria-label", title);
  }
  const updater = createUpdateController({
    check: () => invoke<boolean>("check_for_updates"),
    listen,
    schedule: (cb, ms) => { const t = window.setTimeout(cb, ms); return () => window.clearTimeout(t); },
    reportError: (msg, err) => console.error(msg, err),
  });
  updater.subscribe(paintUpdateUi);
  const runUpdateAction = () => { void updater.action(); };
  updateBtn.addEventListener("click", runUpdateAction);

  let providerSaving = false;
  const providerBtn = (id: ProviderId) => root.querySelector<HTMLButtonElement>(`[data-provider="${id}"]`);
  const isProviderOn = (id: ProviderId) => providerBtn(id)?.classList.contains("on") ?? false;
  const countEnabled = () => PROVIDER_IDS.filter(isProviderOn).length;
  const applyProviderBtn = (id: ProviderId, on: boolean) => {
    const btn = providerBtn(id);
    if (!btn) return;
    btn.classList.toggle("on", on);
    btn.classList.toggle("off", !on);
    btn.setAttribute("aria-pressed", String(on));
    const badge = btn.querySelector<HTMLElement>(".provider-status-badge");
    if (badge) badge.textContent = on ? PROVIDER_VISIBLE : PROVIDER_HIDDEN;
  };
  const syncProviderLocks = () => {
    const onlyOne = countEnabled() <= 1;
    for (const id of PROVIDER_IDS) {
      const btn = providerBtn(id);
      if (!btn) continue;
      const label = btn.querySelector(".provider-card-name")?.textContent?.trim() ?? id;
      const on = isProviderOn(id), locked = onlyOne && on;
      btn.classList.toggle("is-locked", locked);
      btn.disabled = providerSaving || locked;
      btn.title = locked ? `${label}: ${PROVIDER_MINIMUM}` : label;
      const badge = btn.querySelector<HTMLElement>(".provider-status-badge");
      if (badge) badge.textContent = on ? PROVIDER_VISIBLE : PROVIDER_HIDDEN;
    }
  };
  for (const id of PROVIDER_IDS) {
    providerBtn(id)?.addEventListener("click", async () => {
      if (providerSaving) return;
      const next = !isProviderOn(id);
      if (!next && countEnabled() <= 1) return;
      providerSaving = true;
      applyProviderBtn(id, next); syncProviderLocks();
      try { await handlers.onProviderEnabled(id, next); }
      catch (err) { applyProviderBtn(id, !next); console.error("Provider settings save failed", err); }
      finally { providerSaving = false; syncProviderLocks(); }
    });
  }
  syncProviderLocks();

  if (handlers.onClose) q("#btn-close-settings").addEventListener("click", handlers.onClose);

  const diagBtn = q<HTMLButtonElement>("#btn-diag");
  const btnQuit = q<HTMLButtonElement>("#btn-quit");
  let diagTimer: ReturnType<typeof setTimeout> | undefined;
  let quitTimer: ReturnType<typeof setTimeout> | null = null;
  let destroyed = false;
  const paintDiag = (state: keyof typeof DIAG_LABELS) => {
    if (destroyed) return;
    const label = DIAG_LABELS[state];
    diagBtn.dataset.feedback = state;
    diagBtn.disabled = state === "loading";
    diagBtn.classList.toggle("is-done", state === "done");
    diagBtn.setAttribute("aria-busy", String(state === "loading"));
    diagBtn.setAttribute("aria-label", label);
    diagBtn.querySelector<HTMLElement>(".diag-text-idle")!.textContent = label;
  };
  diagBtn.addEventListener("click", async () => {
    if (diagBtn.disabled) return;
    clearTimeout(diagTimer); paintDiag("loading");
    try {
      await handlers.onDiagnostics(); paintDiag("done");
      if (!destroyed) diagTimer = setTimeout(() => paintDiag("idle"), 1500);
    } catch (err) { console.error("Failed to copy diagnostics", err); paintDiag("error"); }
  });
  const resetQuit = () => {
    if (quitTimer) { clearTimeout(quitTimer); quitTimer = null; }
    btnQuit.classList.remove("is-confirming");
    btnQuit.title = "TokenUsage 종료";
    btnQuit.setAttribute("aria-label", "TokenUsage 종료");
  };
  btnQuit.addEventListener("click", () => {
    if (btnQuit.classList.contains("is-confirming")) { resetQuit(); handlers.onQuit(); }
    else {
      btnQuit.classList.add("is-confirming");
      btnQuit.title = "다시 누르면 종료됩니다 (3초 후 취소)";
      btnQuit.setAttribute("aria-label", "다시 누르면 종료됩니다 (3초 후 취소)");
      quitTimer = setTimeout(resetQuit, 3000);
    }
  });

  return {
    show() { visible = true; sheet.classList.add("visible"); },
    hide() { visible = false; resetQuit(); sheet.classList.remove("visible"); },
    isVisible: () => visible,
    syncProviderEnabled(st: AppSettings) {
      PROVIDER_IDS.forEach(id => applyProviderBtn(id, st[id]?.enabled !== false));
      syncProviderLocks();
    },
    destroy() {
      destroyed = true; clearTimeout(diagTimer); resetQuit();
      updateBtn.removeEventListener("click", runUpdateAction);
      updater.destroy();
    },
    getContentHeight(scale = 1): number {
      const detail = root.closest<HTMLElement>(".notch-detail");
      if (!detail?.offsetHeight) return Math.round(SETTINGS_PANEL_HEIGHT * scale);
      const saved = tabPanelEls.map(p => ({ p, hidden: p.hidden, flex: p.style.flex, minHeight: p.style.minHeight }));
      let tallest = 0, headerH = 0, tabsH = 0;
      try {
        for (const { p } of saved) { p.hidden = false; p.style.flex = "none"; p.style.minHeight = "0"; }
        for (const { p } of saved) tallest = Math.max(tallest, p.offsetHeight);
        headerH = headerEl.offsetHeight; tabsH = tabsEl.offsetHeight;
      } finally {
        for (const { p, hidden, flex, minHeight } of saved) { p.hidden = hidden; p.style.flex = flex; p.style.minHeight = minHeight; }
      }
      const sheetStyle = getComputedStyle(sheet);
      let chrome = 0;
      for (const [el, fixed, pre] of [[detail, null, null], [sheet, null, sheetStyle], [scrollEl, null, null], [headerEl, headerH, null], [tabsEl, tabsH, null]] as const) {
        const s = pre ?? getComputedStyle(el);
        chrome += (fixed ?? parseFloat(s.paddingTop) + parseFloat(s.paddingBottom) + parseFloat(s.borderTopWidth) + parseFloat(s.borderBottomWidth))
          + parseFloat(s.marginTop) + parseFloat(s.marginBottom);
      }
      return Math.ceil(tallest + chrome + (parseFloat(sheetStyle.rowGap) || 0) * (sheet.children.length - 1));
    },
  };
}
