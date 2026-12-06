import { describe, expect, it } from "vitest";
import {
  clampPct, formatCountdown, formatModelLabel, formatPct, formatProviderStatus,
  formatWindowLabel, formatWindowReset, isOver, levelClass, modelSegments,
} from "./format";

describe("format helpers", () => {
  it.each([
    ["unavailable", "Reading Antigravity CLI quota", "Loading…"],
    ["auth_required", "OAuth expired; run login again", "Sign in required"],
    ["unavailable", "agy timed out after 30 seconds", "Request timed out"],
    ["degraded", "Usage unavailable", "Usage unavailable"],
    ["unavailable", "Unexpected response\ndetail", "Unable to fetch usage"],
    ["ok", null, ""],
  ])("summarizes status %s", (status, message, expected) => {
    expect(formatProviderStatus(status, message)).toBe(expected);
  });

  it("clamps percentages, detects overage, and maps risk levels", () => {
    expect([clampPct(null), clampPct(undefined), clampPct(NaN)]).toEqual([null, null, null]);
    expect([clampPct(-4), clampPct(40), clampPct(140)]).toEqual([0, 40, 100]);
    expect(isOver(10, "over limit")).toBe(true);
    expect(isOver(10, null, 120, 100)).toBe(true);
    expect(isOver(101)).toBe(true);
    expect(isOver(40, "estimate (context tokens)")).toBe(false);
    expect([
      levelClass(0, false, true), levelClass(50, true, false), levelClass(null),
      levelClass(0), levelClass(50), levelClass(50.01), levelClass(75),
      levelClass(75.01), levelClass(90), levelClass(90.01), levelClass(100), levelClass(125),
    ]).toEqual([
      "level-idle", "level-over", "level-na", "level-ok", "level-ok", "level-caution",
      "level-caution", "level-warn", "level-warn", "level-critical", "level-critical", "level-critical",
    ]);
    expect([formatPct(125, true), formatPct(0), formatPct(0, false, true), formatPct(null), formatPct(41.4), formatPct(80, true)])
      .toEqual(["125%", "0%", "—", "—", "41%", "100%"]);
  });

  it("formats window labels, resets, and countdowns", () => {
    const base = Date.parse("2026-08-01T00:00:00Z");
    expect([formatWindowLabel("rolling_5h"), formatWindowLabel("rolling5h"), formatWindowLabel("weekly"), formatWindowLabel("monthly"), formatWindowLabel("5h · over"), formatWindowLabel("Custom"), formatWindowLabel(null)])
      .toEqual(["5h", "5h", "Week", "Month", "5h", "Custom", ""]);
    expect(formatWindowReset({ resetsAt: "2026-08-01T12:00:00Z", idle: true, over: false })).toBe("");
    expect(formatWindowReset({ resetsAt: "2020-01-01T00:00:00Z", idle: false, over: false, now: base }).startsWith("↻ soon")).toBe(true);
    expect(formatWindowReset({ resetsAt: "2026-08-02T00:00:00Z", idle: false, over: true, now: base }).startsWith("Over ·")).toBe(true);
    expect(formatCountdown("2026-08-01T00:00:00Z", base)).toBe("soon");
    expect(formatCountdown(null)).toBe("");
    expect(formatCountdown(new Date(base + 7800_000).toISOString(), base)).toBe("2h 10m");
    expect(formatCountdown(new Date(base + 48 * 3600_000).toISOString(), base)).toBe("2d");
  });

  it("formats model labels and merges reasoning/3.8-flash variants", () => {
    const cases: Array<[string, string]> = [
      ["gpt-6-astra", "6 Astra"], ["gpt-6.1-sol", "6.1 Sol"], ["gpt-4o", "4o"], ["gpt-4o-mini", "4o Mini"],
      ["claude-3-5-sonnet-20241022", "3.5 Sonnet"], ["claude-3-opus-20240229", "3 Opus"],
      ["claude-opus-5-5-high", "5.5 Opus"], ["claude-sonnet-5-5-low", "5.5 Sonnet"],
      ["gemini-1.5-pro", "1.5 Pro"], ["gemini-2.0-flash", "2.0 Flash"], ["gemini-2.0-flash-lite", "2.0 Flash Lite"],
      ["gemini-2.0-flash-thinking-exp", "2.0 Flash Thinking"], ["gemini-1.5-flash-8b", "1.5 Flash 8B"],
      ["gemini-3.8-flash-high", "3.8 Flash"], ["gemini-3.8-flash-low", "3.8 Flash"],
      ["gemini-3.8-flash-tiered", "3.8 Flash"], ["gemini-3.8-flash-tiered-high", "3.8 Flash"],
      ["3.8-flash-tiered", "3.8 Flash"], ["3.8 Flash tiered", "3.8 Flash"],
      ["gemini-4-argon-high", "4 Argon"], ["gemini-4-argon-low", "4 Argon"],
      ["super-extra-long-unknown-model-exceeding-limit", "super extra long unknow…"],
    ];
    for (const [input, expected] of cases) expect(formatModelLabel(input)).toBe(expected);

    const c = (i: number, o: number) => ({ input: i, output: o, cache_read: null, cache_write: null, reasoning: null });
    expect(modelSegments({
      models: [{ model: "gemini-4-argon-high", counts: c(600, 200) }, { model: "gemini-4-argon-low", counts: c(300, 100) }],
      totals: c(900, 300),
    })).toMatchObject([{ label: "4 Argon", share: 100 }]);
    expect(modelSegments({
      models: [{ model: "gemini-3.8-flash-high", counts: c(12000, 400) }, { model: "gemini-3.8-flash-tiered", counts: c(8000, 200) }],
      totals: c(20000, 600),
    })).toMatchObject([{ label: "3.8 Flash", model: "3.8 Flash", share: 100 }]);
  });
});
