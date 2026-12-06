import { describe, expect, it, vi } from "vitest";
import { createLiquidLoop } from "./liquid-loop";

describe("Liquid capture loop", () => {
  it("coalesces refresh storms, sleeps until idle deadline, and wakes from Infinity interval", async () => {
    vi.useFakeTimers();
    try {
      let tick!: (t: number) => void, finish!: (v: null) => void;
      const req = vi.fn(cb => { tick = cb; return 1; });
      const cap = vi.fn(() => new Promise<null>(res => { finish = res; }));
      const loop = createLiquidLoop({ request: req, cancel: vi.fn(), interval: () => 1000, capture: cap, paint: vi.fn(), dispose: vi.fn(), release: async () => {}, fail: vi.fn() });
      loop.setEnabled(true); tick(performance.now());
      for (let i = 0; i < 100; i++) loop.refresh();
      expect(req).toHaveBeenCalledTimes(1);
      finish(null); await vi.advanceTimersByTimeAsync(0);
      expect(req).toHaveBeenCalledTimes(2);
      tick(performance.now()); finish(null); await vi.advanceTimersByTimeAsync(0);
      await vi.advanceTimersByTimeAsync(999);
      expect(req).toHaveBeenCalledTimes(2);
      await vi.advanceTimersByTimeAsync(1);
      expect(req).toHaveBeenCalledTimes(3);
      loop.setEnabled(false); await vi.advanceTimersByTimeAsync(5000);
      expect(req).toHaveBeenCalledTimes(3);
      loop.destroy();
    } finally { vi.useRealTimers(); }

    let reqs = 0, tick!: (t: number) => void;
    const inf = createLiquidLoop({ request: cb => { tick = cb; return ++reqs; }, cancel: () => {}, interval: () => Infinity, capture: async () => "f", paint: vi.fn(), dispose: vi.fn(), release: async () => {}, fail: vi.fn() });
    inf.setEnabled(true); tick(0);
    for (let i = 0; i < 6; i++) await Promise.resolve();
    expect(reqs).toBe(1);
    inf.refresh(); expect(reqs).toBe(2);
    inf.destroy();
  });

  it("preserves fractional timing and handles stale frames and failures safely", async () => {
    vi.useFakeTimers();
    try {
      for (const rate of [30, 60]) {
        let tick: (t: number) => void = () => {};
        const paint = vi.fn();
        const loop = createLiquidLoop({ request: cb => { tick = cb; return 1; }, cancel: () => {}, interval: () => 1000 / rate, capture: async () => null, paint, dispose: () => {}, release: async () => {}, fail: vi.fn() });
        loop.setEnabled(true);
        for (let s = 0; s <= 120; s++) { tick(s * 8.3); await vi.advanceTimersByTimeAsync(0); }
        expect(paint.mock.calls.length).toBeGreaterThanOrEqual(rate);
        expect(paint.mock.calls.length).toBeLessThanOrEqual(rate + 1);
        loop.destroy();
      }
    } finally { vi.useRealTimers(); }

    let tick: (t: number) => void = () => {}, finish!: (f: string) => void;
    const order: string[] = [];
    const loop = createLiquidLoop({
      request: cb => { tick = cb; return 1; }, cancel: () => {}, interval: () => 0,
      capture: () => new Promise<string>(res => { finish = res; order.push("capture"); }),
      paint: v => order.push(`paint:${v}`), dispose: v => order.push(`dispose:${v}`),
      release: async () => { order.push("release"); }, fail: vi.fn(),
    });
    loop.setEnabled(true); tick(0); tick(16);
    loop.setEnabled(false); loop.setEnabled(true); finish("stale");
    await vi.waitFor(() => expect(order).toEqual(["capture", "dispose:stale", "release"]));
    tick(32); loop.destroy(); finish("last");
    await vi.waitFor(() => expect(order[order.length - 1]).toBe("release"));
    expect(order).not.toContain("paint:stale");

    const release = vi.fn(async () => {}), fail = vi.fn();
    const errLoop = createLiquidLoop({ request: cb => { tick = cb; return 1; }, cancel: () => {}, interval: () => 0, capture: async () => { throw Error("fail"); }, paint: vi.fn(), dispose: vi.fn(), release, fail });
    errLoop.setEnabled(true); tick(0);
    await vi.waitFor(() => expect(release).toHaveBeenCalledOnce());
    expect(fail).toHaveBeenCalledOnce();
    errLoop.setEnabled(false); errLoop.setEnabled(true); tick(16);
    await vi.waitFor(() => expect(release).toHaveBeenCalledTimes(2));
    errLoop.destroy();
  });
});
