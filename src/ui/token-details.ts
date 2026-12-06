import type { TokenCounts, TokenPeriod, TokenUsageSnapshot } from "./types";
import { formatTokenPercent, isSafeCount, tokenTotal } from "./format";

const MISSING = "—";
const integerFormat = new Intl.NumberFormat("ko-KR", { maximumFractionDigits: 0 });
const compactFormat = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 1 });
const TOKEN_PERIODS = [{ id: "today", label: "오늘" }, { id: "yesterday", label: "어제" }, { id: "month", label: "최근 30일" }] as const;
const EMPTY_PERIOD: TokenPeriod = { models: [], totals: { input: null, output: null, cache_read: null, cache_write: null, reasoning: null } };

export const cacheReadPercent = (c: TokenCounts): number | null =>
  isSafeCount(c.input) && c.input > 0 && isSafeCount(c.cache_read) && c.cache_read <= c.input
    ? c.cache_read / c.input * 100 : null;

export const formatCachePercent = (value: number | null): string => {
  const pct = formatTokenPercent(value);
  return pct === MISSING ? pct : `${pct} Hit`;
};

export const formatTokens = (value: number | null): string =>
  !isSafeCount(value) ? MISSING : `${value < 10_000 ? integerFormat.format(value) : compactFormat.format(value)} Tok`;

const SVG_NS = "http://www.w3.org/2000/svg";
const CACHE_CHART_W = 180;
const CACHE_CHART_H = 22;
const CACHE_PAD_Y = 3;

export function mountTokenDetails(root: HTMLElement, onResize: () => void): { update(snapshot: TokenUsageSnapshot | null): void } {
  root.classList.add("token-details-root");
  root.hidden = true;
  root.innerHTML = `<details class="token-details"><summary aria-label="토큰 상세"><span class="token-chevron" aria-hidden="true"></span></summary>
    <div class="token-content"><table class="token-overview" aria-label="기간별 토큰 사용량과 캐시 비중"><tbody></tbody></table><div class="token-trend"></div><div class="token-trend token-cache-trend"></div></div></details>`;
  root.querySelector("details")!.addEventListener("toggle", onResize);
  const tbody = root.querySelector(".token-overview tbody")!;
  const trendEl = root.querySelector<HTMLElement>(".token-trend")!;
  const cacheTrendEl = root.querySelector<HTMLElement>(".token-cache-trend")!;
  let overviewKey = "";

  return {
    update(snapshot) {
      const hidden = snapshot === null;
      const visibilityChanged = root.hidden !== hidden;
      root.hidden = hidden;
      if (!snapshot) { if (visibilityChanged) onResize(); return; }
      const nextKey = JSON.stringify([snapshot.today, snapshot.yesterday, snapshot.month, snapshot.daily, snapshot.as_of.slice(0, 10)]);
      if (nextKey === overviewKey) { if (visibilityChanged) onResize(); return; }
      overviewKey = nextKey;
      tbody.replaceChildren(...TOKEN_PERIODS.map(({ id, label }) => {
        const data = snapshot[id] ?? EMPTY_PERIOD;
        const total = tokenTotal(data.totals);
        const row = document.createElement("tr");
        const th = Object.assign(document.createElement("th"), { scope: "row", textContent: label });
        const td = document.createElement("td");
        const tok = Object.assign(document.createElement("span"), { className: "token-overview-total", textContent: formatTokens(total) });
        tok.setAttribute("aria-label", `총 토큰 ${tok.textContent}`);
        if (isSafeCount(total)) tok.title = `${compactFormat.format(total)} Tok`;
        const sep = Object.assign(document.createElement("span"), { className: "token-overview-separator", textContent: "·" });
        sep.setAttribute("aria-hidden", "true");
        const cache = Object.assign(document.createElement("span"), {
          className: "token-overview-cache",
          textContent: formatCachePercent(cacheReadPercent(data.totals)),
          title: "전체 입력 토큰 중 캐시에서 읽은 토큰의 비율",
        });
        td.append(tok, sep, cache);
        row.append(th, td);
        return row;
      }));
      renderTrends(trendEl, cacheTrendEl, snapshot);
      onResize();
    },
  };
}

interface DailyPoint {
  cur: Date;
  total: number | null;
  cachePct: number | null;
}

function buildDailyPoints(snapshot: TokenUsageSnapshot): DailyPoint[] | null {
  const date = /^(\d{4})-(\d{2})-(\d{2})/.exec(snapshot.as_of);
  if (!date) return null;
  const baseDate = new Date(Number(date[1]), Number(date[2]) - 1, Number(date[3]));
  const dailyMap = new Map((snapshot.daily ?? []).map(item => [item.date, item.totals]));
  return Array.from({ length: 30 }, (_, idx) => {
    const cur = new Date(baseDate.getFullYear(), baseDate.getMonth(), baseDate.getDate() - (29 - idx));
    const key = `${cur.getFullYear()}-${String(cur.getMonth() + 1).padStart(2, "0")}-${String(cur.getDate()).padStart(2, "0")}`;
    const counts = dailyMap.get(key);
    return { cur, total: counts ? tokenTotal(counts) : null, cachePct: counts ? cacheReadPercent(counts) : null };
  });
}

function renderTrends(usageRoot: HTMLElement, cacheRoot: HTMLElement, snapshot: TokenUsageSnapshot): void {
  const days = buildDailyPoints(snapshot);
  renderUsageTrend(usageRoot, days);
  renderCacheTrend(cacheRoot, days);
}

function renderUsageTrend(root: HTMLElement, days: DailyPoint[] | null): void {
  const label = Object.assign(document.createElement("span"), {
    className: "token-trend-label", textContent: "사용 추이", title: "최근 30일 일별 토큰 사용량",
  });
  if (!days) { root.replaceChildren(label, Object.assign(document.createElement("span"), { textContent: MISSING })); return; }
  const maximum = Math.max(1, ...days.map(d => d.total).filter(isSafeCount));
  const chart = Object.assign(document.createElement("div"), { className: "token-trend-chart" });
  chart.setAttribute("role", "img");
  chart.setAttribute("aria-label", "최근 30일 일별 총 토큰 사용량. 빈 자리는 기록 없음입니다.");
  for (const { cur, total } of days) {
    const bar = Object.assign(document.createElement("span"), { className: "token-trend-day" });
    bar.dataset.state = total === null ? "unknown" : total === 0 ? "zero" : "value";
    const tip = `${cur.getMonth() + 1}월 ${cur.getDate()}일 · ${total === null ? "기록 없음" : `${compactFormat.format(total)} Tok`}`;
    bar.dataset.tip = tip;
    bar.setAttribute("aria-label", tip);
    if (isSafeCount(total) && total > 0) bar.style.setProperty("--day-height", `${total / maximum * 100}%`);
    chart.append(bar);
  }
  root.replaceChildren(label, chart);
}

function svgEl(tag: string, attrs: Record<string, string>): Element {
  const el = typeof document.createElementNS === "function" ? document.createElementNS(SVG_NS, tag) : document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  return el;
}

function renderCacheTrend(root: HTMLElement, days: DailyPoint[] | null): void {
  const label = Object.assign(document.createElement("span"), {
    className: "token-trend-label", textContent: "캐시 히트", title: "최근 30일 일별 캐시 히트 비율",
  });
  if (!days) { root.replaceChildren(label, Object.assign(document.createElement("span"), { textContent: MISSING })); return; }

  const chart = Object.assign(document.createElement("div"), { className: "token-cache-chart" });
  chart.setAttribute("role", "img");
  chart.setAttribute("aria-label", "최근 30일 일별 캐시 히트 비율 추이. 빈 자리는 기록 없음입니다.");

  const svg = svgEl("svg", {
    class: "token-cache-svg",
    viewBox: `0 0 ${CACHE_CHART_W} ${CACHE_CHART_H}`,
    preserveAspectRatio: "none",
    "aria-hidden": "true",
  });
  const baseY = CACHE_CHART_H - CACHE_PAD_Y;
  const spanY = CACHE_CHART_H - CACHE_PAD_Y * 2;
  svg.append(svgEl("line", {
    class: "token-cache-baseline",
    x1: "0", y1: String(baseY), x2: String(CACHE_CHART_W), y2: String(baseY),
  }));

  const segments: { x: number; y: number }[][] = [];
  let current: { x: number; y: number }[] = [];
  for (let idx = 0; idx < days.length; idx++) {
    const pct = days[idx].cachePct;
    if (pct === null) {
      if (current.length > 0) { segments.push(current); current = []; }
      continue;
    }
    const clamped = Math.max(0, Math.min(100, pct));
    const x = Number(((idx + 0.5) / 30 * CACHE_CHART_W).toFixed(2));
    const y = Number((CACHE_PAD_Y + (1 - clamped / 100) * spanY).toFixed(2));
    current.push({ x, y });
  }
  if (current.length > 0) segments.push(current);

  for (const seg of segments) {
    if (seg.length === 1) {
      const { x, y } = seg[0];
      svg.append(svgEl("line", {
        class: "token-cache-point",
        x1: String(x), y1: String(y), x2: String(x), y2: String(y),
      }));
    } else {
      const pts = seg.map(p => `${p.x},${p.y}`).join(" ");
      const areaPts = `${seg[0].x},${baseY} ${pts} ${seg[seg.length - 1].x},${baseY}`;
      svg.append(svgEl("polygon", { class: "token-cache-area", points: areaPts }));
      svg.append(svgEl("polyline", { class: "token-cache-line", points: pts }));
    }
  }

  const slots = Object.assign(document.createElement("div"), { className: "token-cache-slots" });
  for (const { cur, cachePct } of days) {
    const day = Object.assign(document.createElement("span"), { className: "token-cache-day" });
    day.dataset.state = cachePct === null ? "unknown" : "value";
    const tip = `${cur.getMonth() + 1}월 ${cur.getDate()}일 · ${cachePct === null ? "기록 없음" : formatCachePercent(cachePct)}`;
    day.dataset.tip = tip;
    day.setAttribute("aria-label", tip);
    if (cachePct !== null) {
      const clamped = Math.max(0, Math.min(100, cachePct));
      const yPct = (CACHE_PAD_Y + (1 - clamped / 100) * spanY) / CACHE_CHART_H * 100;
      day.style.setProperty("--hit-y", `${yPct.toFixed(2)}%`);
    }
    slots.append(day);
  }

  chart.append(svg, slots);
  root.replaceChildren(label, chart);
}
