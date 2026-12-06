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

export function mountTokenDetails(root: HTMLElement, onResize: () => void): { update(snapshot: TokenUsageSnapshot | null): void } {
  root.classList.add("token-details-root");
  root.hidden = true;
  root.innerHTML = `<details class="token-details"><summary aria-label="토큰 상세"><span class="token-chevron" aria-hidden="true"></span></summary>
    <div class="token-content"><table class="token-overview" aria-label="기간별 토큰 사용량과 캐시 비중"><tbody></tbody></table><div class="token-trend"></div></div></details>`;
  root.querySelector("details")!.addEventListener("toggle", onResize);
  const tbody = root.querySelector(".token-overview tbody")!;
  const trendEl = root.querySelector<HTMLElement>(".token-trend")!;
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
      renderTrend(trendEl, snapshot);
      onResize();
    },
  };
}

function renderTrend(root: HTMLElement, snapshot: TokenUsageSnapshot): void {
  const label = Object.assign(document.createElement("span"), {
    className: "token-trend-label", textContent: "사용 추이", title: "최근 30일 일별 토큰 사용량",
  });
  const date = /^(\d{4})-(\d{2})-(\d{2})/.exec(snapshot.as_of);
  if (!date) { root.replaceChildren(label, Object.assign(document.createElement("span"), { textContent: MISSING })); return; }
  const baseDate = new Date(Number(date[1]), Number(date[2]) - 1, Number(date[3]));
  const totals = new Map((snapshot.daily ?? []).map(item => [item.date, tokenTotal(item.totals)]));
  const maximum = Math.max(1, ...[...totals.values()].filter(isSafeCount));
  const chart = Object.assign(document.createElement("div"), { className: "token-trend-chart" });
  chart.setAttribute("role", "img");
  chart.setAttribute("aria-label", "최근 30일 일별 총 토큰 사용량. 빈 자리는 기록 없음입니다.");
  for (let offset = 29; offset >= 0; offset--) {
    const cur = new Date(baseDate.getFullYear(), baseDate.getMonth(), baseDate.getDate() - offset);
    const key = `${cur.getFullYear()}-${String(cur.getMonth() + 1).padStart(2, "0")}-${String(cur.getDate()).padStart(2, "0")}`;
    const total = totals.get(key) ?? null;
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
