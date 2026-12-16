export const OPACITY_MIN_PCT = 0, OPACITY_MAX_PCT = 100, OPACITY_STEP_PCT = 5;
export const OPACITY_MIN = 0.35, OPACITY_DEFAULT = 0.92;
export const OPACITY_INTERVALS = (OPACITY_MAX_PCT - OPACITY_MIN_PCT) / OPACITY_STEP_PCT;

export const snapOpacityPct = (pct: number) =>
  Math.round(Math.min(OPACITY_MAX_PCT, Math.max(OPACITY_MIN_PCT, pct)) / OPACITY_STEP_PCT) * OPACITY_STEP_PCT;

export const opacityToPct = (o: number) => {
  const safe = Number.isFinite(o) ? o : OPACITY_DEFAULT;
  return snapOpacityPct(Math.round((Math.min(1, Math.max(OPACITY_MIN, safe)) - OPACITY_MIN) / (1 - OPACITY_MIN) * 100));
};

export const pctToOpacity = (pct: number) =>
  Number((OPACITY_MIN + (snapOpacityPct(pct) / 100) * (1 - OPACITY_MIN)).toFixed(3));

export const opacityStepIndex = (pct: number) => (snapOpacityPct(pct) - OPACITY_MIN_PCT) / OPACITY_STEP_PCT;
export const meterFillPct = (pct: number) => (opacityStepIndex(pct) / OPACITY_INTERVALS) * 100;

export const opacityTicksHtml = () =>
  Array.from({ length: OPACITY_INTERVALS }, (_, i) =>
    `<span class="opacity-tick${((i + 1) * OPACITY_STEP_PCT) % 10 === 0 ? " major" : ""}" data-index="${i}"></span>`).join("");

export function applyPanelOpacity(panel: HTMLElement, opacity: number): void {
  const safe = Number.isFinite(opacity) ? opacity : OPACITY_DEFAULT;
  const o = Math.min(1, Math.max(OPACITY_MIN, safe));
  const fg = Math.min(1, Math.max(0.4, o * 0.94 + 0.04));
  const accent = Math.min(1, Math.max(0.36, o * 0.96 + 0.02));
  const chrome = Math.min(1, Math.max(0.28, o * 0.9 + 0.04));
  const n = (o - OPACITY_MIN) / (1 - OPACITY_MIN);
  const liquid = n <= 0.5 ? (n / 0.5) * 0.15 : n <= 0.7 ? 0.15 + ((n - 0.5) / 0.2) * 0.1 : 0.25 + ((n - 0.7) / 0.3) * 0.75;
  const targets = typeof document !== "undefined" ? [panel, document.documentElement] : [panel];
  const vars: Array<[string, number]> = [
    ["--panel-opacity", o], ["--liquid-opacity", liquid], ["--fg-opacity", fg],
    ["--accent-opacity", accent], ["--chrome-opacity", chrome], ["--tint-strength", chrome],
  ];
  for (const el of targets) for (const [k, v] of vars) el.style.setProperty(k, String(v));
}
