import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cacheReadPercent, formatCachePercent, formatTokens, mountTokenDetails } from "./token-details";
import type { TokenUsageSnapshot } from "./types";
import { tokenTotal, modelSegments, formatTokenPercent } from "./format";

class MockNode {
  className = ""; hidden = false; textContent = ""; title = "";
  dataset: Record<string, string> = {}; children: MockNode[] = []; attributes: Record<string, string> = {};
  style: Record<string, any> = { setProperty: vi.fn() }; classList = { add: vi.fn() }; addEventListener = vi.fn();
  constructor(public tagName = "div") {}
  append(...n: MockNode[]) { this.children.push(...n); }
  replaceChildren(...n: MockNode[]) { this.children = [...n]; }
  setAttribute(k: string, v: string) { this.attributes[k] = v; }
  querySelector<T = MockNode>(sel: string): T | null {
    const pick = (pred: (c: MockNode) => boolean, tag: string, cls = "") => {
      let f = this.children.find(pred);
      if (!f) { f = new MockNode(tag); f.className = cls; this.children.push(f); }
      return f as unknown as T;
    };
    if (sel === "details") return pick(c => c.tagName === "details", "details");
    if (sel === ".token-overview tbody") return pick(c => c.tagName === "tbody", "tbody");
    if (sel === ".token-trend") return pick(c => c.className === "token-trend", "div", "token-trend");
    if (sel === ".token-cache-trend") return pick(c => c.className === "token-cache-trend", "div", "token-cache-trend");
    return new MockNode() as unknown as T;
  }
}

describe("recorded token display and component", () => {
  const counts = { input: 1000, cache_read: 750, cache_write: 100, output: 200, reasoning: 50 };
  it("formats ratios, avoids double counting, validates totals, and ranks model segments", () => {
    expect([formatTokenPercent(null), formatTokenPercent(0), formatTokenPercent(100), formatTokenPercent(100 / 1.1)]).toEqual(["—", "0%", "100%", "90.9%"]);
    expect(tokenTotal(counts)).toBe(1200);
    expect(cacheReadPercent(counts)).toBe(75);
    expect([formatTokens(null), formatTokens(0), formatCachePercent(null), formatCachePercent(0), formatCachePercent(85), formatTokens(Number.MAX_SAFE_INTEGER + 1)])
      .toEqual(["—", "0 Tok", "—", "0% Hit", "85% Hit", "—"]);
    expect(cacheReadPercent({ ...counts, input: 0, cache_read: 0 })).toBeNull();
    expect(cacheReadPercent({ ...counts, cache_read: null })).toBeNull();
    expect(cacheReadPercent({ ...counts, cache_read: 1001 })).toBeNull();
    expect(tokenTotal({ ...counts, input: null })).toBeNull();
    expect(cacheReadPercent({ ...counts, input: 1100, cache_read: 750 })).toBeCloseTo(68.1818, 3);

    const data = {
      models: [{ model: "gpt-6-astra", counts: { ...counts, input: 100, output: 20, cache_read: 0 } }, { model: "gpt-6.1-sol", counts }],
      totals: { ...counts, input: 1100, output: 220 },
    };
    const segs = modelSegments(data);
    expect(segs.map(s => s.label)).toEqual(["6.1 Sol", "6 Astra"]);
    expect(segs[0].share).toBeCloseTo(100 / 1.1);
    expect(segs[0].lightness).toBeLessThan(segs[1].lightness);
    expect(segs[0].color).toContain("var(--model-base-color) 100%");
    expect(modelSegments({ ...data, totals: { ...data.totals, input: null } })).toEqual([]);
  });

  beforeEach(() => vi.stubGlobal("document", {
    createElement: (t: string) => new MockNode(t),
    createElementNS: (_ns: string, t: string) => new MockNode(t),
  }));
  afterEach(() => vi.unstubAllGlobals());

  it("renders 30-day fixed trend chart, cache hit line chart, and summary rows", () => {
    const root = new MockNode();
    const view = mountTokenDetails(root as unknown as HTMLElement, vi.fn());
    const c = (input: number, output: number, cache_read = 0) => ({ input, output, cache_read, cache_write: null, reasoning: null });
    const snapshot: TokenUsageSnapshot = {
      source: "local_records", status: "ready", as_of: "2026-10-20T12:00:00Z",
      today: { models: [], totals: c(100, 20) }, yesterday: { models: [], totals: c(80, 10) },
      week: { models: [], totals: c(500, 50) }, month: { models: [], totals: c(5000, 400) },
      daily: [
        { date: "2026-10-15", totals: c(1_000, 100, 500) },
        { date: "2026-10-19", totals: c(24_000, 1_000, 18_000) },
        { date: "2026-10-20", totals: c(1_200_000, 50_000, 1_200_000) },
      ],
      windows: [],
    };
    view.update(snapshot);
    const tbody = root.querySelector(".token-overview tbody")!;
    expect(tbody.children.map(tr => tr.children[0]?.textContent)).toEqual(["오늘", "어제", "최근 30일"]);
    expect(tbody.children[0].children[1].children[0].textContent).toBe("120 Tok");
    expect(tbody.children[0].children[1].children[2].textContent).toBe("0% Hit");
    const trend = root.querySelector(".token-trend")!;
    expect(trend.children[0]).toMatchObject({ textContent: "사용 추이", title: "최근 30일 일별 토큰 사용량" });
    const chart = trend.children[1];
    expect(chart.children).toHaveLength(30);
    expect(chart.children[29].dataset).toMatchObject({ tip: "10월 20일 · 1.3M Tok", state: "value" });
    expect(chart.children[28].dataset).toMatchObject({ tip: "10월 19일 · 25K Tok", state: "value" });
    expect(chart.children[0].dataset.state).toBe("unknown");

    const cacheTrend = root.querySelector(".token-cache-trend")!;
    expect(cacheTrend.children[0]).toMatchObject({ textContent: "캐시 히트", title: "최근 30일 일별 캐시 히트 비율" });
    const cacheChart = cacheTrend.children[1];
    const svg = cacheChart.children[0];
    const slots = cacheChart.children[1];
    expect(svg.tagName).toBe("svg");
    expect(svg.children.map(el => el.attributes.class)).toEqual([
      "token-cache-baseline",
      "token-cache-point",
      "token-cache-area",
      "token-cache-line",
    ]);
    expect(slots.children).toHaveLength(30);
    expect(slots.children[29].dataset).toMatchObject({ tip: "10월 20일 · 100% Hit", state: "value" });
    expect(slots.children[28].dataset).toMatchObject({ tip: "10월 19일 · 75% Hit", state: "value" });
    expect(slots.children[24].dataset).toMatchObject({ tip: "10월 15일 · 50% Hit", state: "value" });
    expect(slots.children[0].dataset).toMatchObject({ tip: "9월 21일 · 기록 없음", state: "unknown" });
    expect(slots.children[29].style.setProperty).toHaveBeenCalledWith("--hit-y", "13.64%");
  });
});
