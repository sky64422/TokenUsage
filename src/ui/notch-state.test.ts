import { describe, it, expect, vi } from "vitest";
import { initialNotchState, reduceNotchState, createCloseDelay, headline } from "./notch-state";
import { positionNotch } from "./notch";
import type { NotchLayout, ProviderSnapshot } from "./types";

const snap = (pct: number | null): ProviderSnapshot => ({
  provider_id: "claude", display_name: "Claude", status: "ok", source: "vendor", message: null, as_of: "",
  primary_used_percent: pct, primary_resets_at: null,
  windows: [{ kind: "weekly", label: "Week", used: pct ?? 0, limit: 100, unit: "percent", used_percent: pct, resets_at: null }],
});

describe("notch interaction, headline, and anchoring", () => {
  it("reduces pin, hover, settings, update, provider removal, and escape transitions", () => {
    expect(reduceNotchState({ provider: "claude", pinned: true, settings: true }, { type: "providers", ids: ["grok"] }))
      .toEqual({ provider: null, pinned: false, settings: true });
    let s = reduceNotchState(initialNotchState(), { type: "pin", id: "claude" });
    s = reduceNotchState(s, { type: "leave" });
    expect(s.provider).toBe("claude");
    expect(reduceNotchState(s, { type: "hover", id: "grok" }).provider).toBe("claude");
    s = reduceNotchState(s, { type: "settings" });
    expect(reduceNotchState(s, { type: "leave" }).settings).toBe(true);
    s = reduceNotchState(s, { type: "escape" });
    expect(s).toMatchObject({ settings: false, provider: "claude" });
    expect(reduceNotchState(s, { type: "escape" }).provider).toBeNull();

    let u = reduceNotchState(initialNotchState(), { type: "update" });
    expect(u).toMatchObject({ update: true, provider: null });
    expect(reduceNotchState(u, { type: "hover", id: "claude" })).toMatchObject({ update: false, provider: "claude" });
  });

  it("cancels pending close delay on re-entry", () => {
    vi.useFakeTimers();
    const closed = vi.fn(), delay = createCloseDelay(closed);
    delay.schedule(); vi.advanceTimersByTime(100); delay.cancel(); vi.advanceTimersByTime(200);
    expect(closed).not.toHaveBeenCalled();
    delay.schedule(); vi.advanceTimersByTime(180);
    expect(closed).toHaveBeenCalledOnce();
    vi.useRealTimers();
  });

  it("computes headline with secondary risk, overage clamping, and missing/auth states", () => {
    const s = snap(10);
    s.windows[0] = { ...s.windows[0], label: "5h", kind: "rolling_5h" };
    s.windows.push({ ...s.windows[0], label: "Week", kind: "weekly", used_percent: 95 });
    expect(headline(s)).toMatchObject({ text: "10%", secondaryRisk: "Week 95%" });
    expect(headline(snap(125))).toMatchObject({ text: "125%", fill: 100, label: "Week" });
    expect(headline(snap(0)).text).toBe("0%");
    expect(headline(snap(null)).text).toBe("—");
    expect(headline({ ...snap(33), status: "auth_required" }).text).toBe("—");
  });

  it("anchors notch edges cleanly for left/bottom and right/top", () => {
    const metrics = { depth: 40, cell: 44, shoulder: 16, inner_radius: 12, inset: 50, detail_radius: 16, drag_threshold: 5, rest_depth: 10, rest_length: 80 };
    const el1 = { style: {} as Record<string, string> };
    const l1: NotchLayout = { edge: "left", anchor_x: "left", anchor_y: "bottom", notch: { x: 0, y: 800, width: 40, height: 188 }, detail: { x: 48, y: 638, width: 228, height: 350 }, window: { x: 0, y: 638, width: 276, height: 350 }, scale: 1, monitor: "test", metrics };
    positionNotch(el1 as any, l1.notch, l1);
    expect(el1.style).toMatchObject({ left: "0px", bottom: "0px", right: "", top: "" });

    const el2 = { style: {} as Record<string, string> };
    const l2: NotchLayout = { edge: "right", anchor_x: "right", anchor_y: "top", notch: { x: 1880, y: 100, width: 40, height: 188 }, detail: { x: 1644, y: 100, width: 228, height: 350 }, window: { x: 1644, y: 100, width: 276, height: 350 }, scale: 1, monitor: "test", metrics };
    positionNotch(el2 as any, l2.notch, l2);
    expect(el2.style).toMatchObject({ right: "0px", top: "0px", left: "", bottom: "" });
  });
});
