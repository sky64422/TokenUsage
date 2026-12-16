import type { TokenCounts, TokenPeriod } from "./types";

export const MODEL_MISSING = "모델 미제공";
const KO_WEEKDAYS = ["일", "월", "화", "수", "목", "금", "토"] as const;
const DARKEST_MODEL = 48;
const MODEL_LIGHTNESS_RANGE = 32;
const MODEL_LABEL_LIMIT = 24;

export const clampPct = (pct: number | null | undefined): number | null =>
  pct == null || Number.isNaN(pct) ? null : Math.min(100, Math.max(0, pct));

export function formatProviderStatus(status: string, message?: string | null): string {
  if (status === "ok") return "";
  if (status === "auth_required") return "Sign in required";
  if (/^reading\b/i.test(message ?? "")) return "Loading…";
  if (/timed?\s*out|timeout/i.test(message ?? "")) return "Request timed out";
  return status === "degraded" ? "Usage unavailable" : "Unable to fetch usage";
}

export function isOver(
  pct: number | null | undefined,
  message?: string | null,
  used?: number,
  limit?: number | null,
): boolean {
  return Boolean(
    (message && /over\s*limit/i.test(message))
    || (used != null && limit != null && limit > 0 && used > limit)
    || (pct != null && !Number.isNaN(pct) && pct > 100),
  );
}

export function formatCountdown(iso: string | null | undefined, now = Date.now()): string {
  if (!iso) return "";
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return "";
  const ms = t - now;
  if (ms <= 0) return "soon";
  const totalMin = Math.floor(ms / 60000);
  const days = Math.floor(totalMin / 1440);
  const hours = Math.floor((totalMin % 1440) / 60);
  const mins = totalMin % 60;
  if (days > 0) return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
  if (hours > 0) return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
  return mins <= 0 ? "soon" : `${mins}m`;
}

export function formatResetClock(iso: string | null | undefined): string {
  const d = iso ? new Date(iso) : null;
  if (!d || Number.isNaN(d.getTime())) return "";
  return d.toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

export function formatResetClockCompact(iso: string | null | undefined): string {
  const d = iso ? new Date(iso) : null;
  if (!d || Number.isNaN(d.getTime())) return "";
  const md = `${d.getMonth() + 1}/${d.getDate()}`;
  const dow = KO_WEEKDAYS[d.getDay()] ?? "";
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  return dow ? `${md} (${dow}) ${hh}:${mm}` : `${md} ${hh}:${mm}`;
}

export function formatWindowReset(opts: {
  resetsAt: string | null | undefined;
  idle: boolean;
  over: boolean;
  now?: number;
}): string {
  if (opts.idle) return "";
  if (opts.over && !opts.resetsAt) return "Over limit";
  const when = formatResetClockCompact(opts.resetsAt);
  if (!when) return "";
  const body = formatCountdown(opts.resetsAt, opts.now) === "soon" ? `↻ soon · ${when}` : `↻ ${when}`;
  return opts.over ? `Over · ${body}` : body;
}

export function levelClass(pct: number | null | undefined, over = false, idle = false): string {
  if (idle) return "level-idle";
  if (over) return "level-over";
  const c = clampPct(pct);
  if (c == null) return "level-na";
  return c > 90 ? "level-critical" : c > 75 ? "level-warn" : c > 50 ? "level-caution" : "level-ok";
}

export function formatPct(pct: number | null | undefined, over = false, idle = false): string {
  if (pct == null || !Number.isFinite(pct) || (idle && pct <= 0)) return "—";
  if (pct > 100) return `${Math.round(pct)}%`;
  return over ? "100%" : `${Math.round(clampPct(pct) ?? 0)}%`;
}

export function formatWindowLabel(labelOrKind: string | null | undefined): string {
  if (!labelOrKind) return "";
  const label = labelOrKind.replace(/\s*·\s*over$/i, "").trim();
  const map: Record<string, string> = { rolling_5h: "5h", rolling5h: "5h", weekly: "Week", monthly: "Month" };
  return map[label] ?? label;
}

export const formatTokenPercent = (value: number | null): string =>
  value === null || !Number.isFinite(value) ? "—" : `${value.toFixed(1).replace(/\.0$/, "")}%`;

const titleWord = (word: string) =>
  !word ? "" : /^8b$/i.test(word) ? "8B" : `${word[0].toUpperCase()}${word.slice(1).toLowerCase()}`;

export function formatModelLabel(model: string): string {
  let s = model.trim();
  if (!s) return MODEL_MISSING;
  if (/^(?:gemini-)?3\.8-flash(?:[- ].*)?$|^3\.8\s+flash(?:[- ].*)?$/i.test(s)) return "3.8 Flash";
  s = s.replace(/-(?:low|medium|high|xhigh|max)$/i, "").replace(/-tiered$/i, "");

  if (/^claude-/i.test(s)) {
    s = s.replace(/^claude-/i, "").replace(/-(?:latest|preview|\d{8})$/i, "")
      .replace(/^(\d+)-(\d+)-(sonnet|haiku|opus)/i, (_, a, b, f) => `${a}.${b} ${titleWord(f)}`)
      .replace(/^(\d+)-(sonnet|haiku|opus)/i, (_, a, f) => `${a} ${titleWord(f)}`)
      .replace(/^(sonnet|haiku|opus)-(\d+)-(\d+)/i, (_, f, a, b) => `${a}.${b} ${titleWord(f)}`)
      .replace(/^(sonnet|haiku|opus)-(\d+)/i, (_, f, a) => `${a} ${titleWord(f)}`);
  } else if (/^gemini-/i.test(s)) {
    s = s.replace(/^gemini-/i, "").replace(/-(?:latest|preview|exp(?:erimental)?|\d{8})$/i, "")
      .replace(/^(\d+(?:\.\d+)?)-(pro|flash|ultra|argon)(?:-(thinking|lite|8b))?/i,
        (_, v, t, u) => [v, titleWord(t), u ? titleWord(u) : ""].filter(Boolean).join(" "));
  } else if (/^gpt-/i.test(s)) {
    s = s.replace(/^gpt-/i, "").replace(/-(?:latest|preview|\d{8})$/i, "")
      .replace(/^(\d+(?:\.\d+)?)-(sol|astra|codex)/i, (_, v, f) => `${v} ${titleWord(f)}`)
      .replace(/-mini$/i, " Mini");
  }

  s = s.replace(/-/g, " ");
  return s.length > MODEL_LABEL_LIMIT ? `${s.slice(0, MODEL_LABEL_LIMIT - 1)}…` : s;
}

export const isSafeCount = (n: number | null): n is number => n !== null && Number.isSafeInteger(n) && n >= 0;

export function tokenTotal(c: TokenCounts): number | null {
  if (!isSafeCount(c.input) || !isSafeCount(c.output)) return null;
  const total = c.input + c.output;
  return Number.isSafeInteger(total) ? total : null;
}

export function modelSegments(data: TokenPeriod) {
  const total = tokenTotal(data.totals);
  if (total === null || total <= 0) return [];
  const grouped = new Map<string, { model: string; label: string; total: number }>();
  for (const row of data.models) {
    const rowTotal = tokenTotal(row.counts);
    if (rowTotal === null) return [];
    const model = row.model || MODEL_MISSING;
    const label = formatModelLabel(model);
    const existing = grouped.get(label);
    if (existing) existing.total += rowTotal;
    else grouped.set(label, { model: label === "3.8 Flash" ? "3.8 Flash" : model, label, total: rowTotal });
  }
  const models = [...grouped.values()];
  if (models.reduce((sum, row) => sum + row.total, 0) !== total) return [];
  models.sort((a, b) => b.total - a.total || a.label.localeCompare(b.label));
  const maximum = models[0]?.total ?? 0;
  return models.map(row => {
    const lightness = DARKEST_MODEL + (1 - row.total / maximum) * MODEL_LIGHTNESS_RANGE;
    return {
      model: row.model,
      label: row.label,
      share: (row.total / total) * 100,
      lightness,
      color: `color-mix(in srgb, var(--model-base-color) ${100 - ((lightness - DARKEST_MODEL) / MODEL_LIGHTNESS_RANGE) * 60}%, white)`,
    };
  });
}
