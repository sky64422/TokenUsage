import fc from "fast-check";
import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn().mockResolvedValue(undefined) }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import {
  MODEL_MISSING,
  clampPct,
  formatCountdown,
  formatModelLabel,
  formatPct,
  formatTokenPercent,
  formatWindowLabel,
  formatWindowReset,
  isOver,
  levelClass,
  modelSegments,
  tokenTotal,
} from "./format";
import { decodeLiquidFrame, liquidContrast, liquidWash } from "./liquid-frame";
import { createLiquidLoop } from "./liquid-loop";
import { createNotchDrag, type DragNotice } from "./notch-drag";
import { initialNotchState, reduceNotchState, type NotchEvent } from "./notch-state";
import { createNotchSurface } from "./notch-surface";
import {
  OPACITY_MAX_PCT,
  OPACITY_MIN,
  OPACITY_MIN_PCT,
  OPACITY_STEP_PCT,
  applyPanelOpacity,
  meterFillPct,
  opacityToPct,
  pctToOpacity,
  snapOpacityPct,
} from "./opacity";
import { cacheReadPercent, formatTokens } from "./token-details";
import { createUpdateController } from "./update-controller";
import type { NotchLayout, ProviderId, TokenCounts, TokenPeriod } from "./types";

const PROVIDER_ARB: fc.Arbitrary<ProviderId> = fc.constantFrom("claude", "codex", "grok", "agy");

function encodeLiquidFrame(width: number, height: number, pixels: Uint8Array): ArrayBuffer {
  const buf = new ArrayBuffer(12 + pixels.byteLength);
  const view = new DataView(buf);
  view.setUint32(0, 0x4c513031, false);
  view.setUint32(4, width, true);
  view.setUint32(8, height, true);
  new Uint8Array(buf, 12).set(pixels);
  return buf;
}

function makeUniformPixels(count: number, r: number, g: number, b: number): Uint8ClampedArray {
  const out = new Uint8ClampedArray(count * 4);
  for (let i = 0; i < count; i++) {
    out[i * 4] = r;
    out[i * 4 + 1] = g;
    out[i * 4 + 2] = b;
    out[i * 4 + 3] = 255;
  }
  return out;
}

describe("bug-fix property tests: formatting & clamping", () => {
  it("clampPct always bounds finite inputs to [0, 100] and is monotonic", () => {
    fc.assert(
      fc.property(
        fc.double({ min: -1e6, max: 1e6, noNaN: true }),
        fc.double({ min: -1e6, max: 1e6, noNaN: true }),
        (a, b) => {
          const ca = clampPct(a)!;
          const cb = clampPct(b)!;
          expect(ca).toBeGreaterThanOrEqual(0);
          expect(ca).toBeLessThanOrEqual(100);
          if (a <= b) expect(ca).toBeLessThanOrEqual(cb);
        },
      ),
    );
    expect(clampPct(Number.NaN)).toBeNull();
    expect(clampPct(null)).toBeNull();
    expect(clampPct(undefined)).toBeNull();
  });

  it("over-limit detection and idle reset suppression always hold", () => {
    fc.assert(
      fc.property(
        fc.double({ min: 100.001, max: 10_000, noNaN: true }),
        fc.date({ min: new Date("2025-01-01T00:00:00Z"), max: new Date("2030-01-01T00:00:00Z"), noInvalidDate: true }),
        (overPct, date) => {
          expect(isOver(overPct)).toBe(true);
          expect(levelClass(overPct, true, false)).toBe("level-over");
          expect(formatPct(overPct, true, false)).toBe(`${Math.round(overPct)}%`);
          expect(formatWindowReset({ resetsAt: date.toISOString(), idle: true, over: true })).toBe("");
          expect(levelClass(overPct, true, true)).toBe("level-idle");
        },
      ),
    );
  });

  it("formatCountdown never emits negative units for arbitrary timestamps", () => {
    fc.assert(
      fc.property(
        fc.integer({ min: 1_700_000_000_000, max: 1_900_000_000_000 }),
        fc.integer({ min: -1_000_000_000, max: 1_000_000_000 }),
        (now, deltaMs) => {
          const iso = new Date(now + deltaMs).toISOString();
          const out = formatCountdown(iso, now);
          expect(out.length).toBeGreaterThan(0);
          expect(out).not.toContain("-");
          if (deltaMs <= 0) expect(out).toBe("soon");
        },
      ),
    );
  });

  it("formatModelLabel always returns a non-empty bounded label", () => {
    fc.assert(
      fc.property(fc.string({ maxLength: 80 }), raw => {
        const label = formatModelLabel(raw);
        expect(label.length).toBeGreaterThan(0);
        expect(label.length).toBeLessThanOrEqual(24);
        if (!raw.trim()) expect(label).toBe(MODEL_MISSING);
      }),
    );
  });

  it("formatWindowLabel strips over suffix and normalizes known period kinds", () => {
    fc.assert(
      fc.property(fc.constantFrom("rolling_5h", "rolling5h", "weekly", "monthly"), kind => {
        const expected = formatWindowLabel(kind);
        expect(formatWindowLabel(`${kind} · over`)).toBe(expected);
        expect(formatWindowLabel(`${kind} · OVER`)).toBe(expected);
      }),
    );
  });
});

describe("bug-fix property tests: opacity & contrast floors", () => {
  it("snapOpacityPct is idempotent, bounded, and step-aligned; pctToOpacity roundtrips monotonically", () => {
    fc.assert(
      fc.property(
        fc.double({ min: -500, max: 500, noNaN: true }),
        fc.double({ min: -500, max: 500, noNaN: true }),
        (a, b) => {
          const sa = snapOpacityPct(a);
          const sb = snapOpacityPct(b);
          expect(sa).toBeGreaterThanOrEqual(OPACITY_MIN_PCT);
          expect(sa).toBeLessThanOrEqual(OPACITY_MAX_PCT);
          expect(sa % OPACITY_STEP_PCT).toBe(0);
          expect(snapOpacityPct(sa)).toBe(sa);
          expect(opacityToPct(pctToOpacity(sa))).toBe(sa);
          expect(meterFillPct(sa)).toBe(sa);
          if (a <= b) {
            expect(sa).toBeLessThanOrEqual(sb);
            expect(pctToOpacity(a)).toBeLessThanOrEqual(pctToOpacity(b));
          }
        },
      ),
    );
  });

  it("applyPanelOpacity preserves low-opacity readability floors and monotonic liquid visibility", () => {
    const readVars = (opacity: number) => {
      const vars = new Map<string, number>();
      const fakeEl = { style: { setProperty: (k: string, v: string) => vars.set(k, Number(v)) } } as unknown as HTMLElement;
      applyPanelOpacity(fakeEl, opacity);
      return vars;
    };
    fc.assert(
      fc.property(
        fc.double({ min: -2, max: 2, noNaN: true }),
        fc.double({ min: -2, max: 2, noNaN: true }),
        (a, b) => {
          const va = readVars(a);
          const vb = readVars(b);
          expect(va.get("--panel-opacity")!).toBeGreaterThanOrEqual(OPACITY_MIN);
          expect(va.get("--panel-opacity")!).toBeLessThanOrEqual(1);
          expect(va.get("--fg-opacity")!).toBeGreaterThanOrEqual(0.4);
          expect(va.get("--accent-opacity")!).toBeGreaterThanOrEqual(0.36);
          expect(va.get("--chrome-opacity")!).toBeGreaterThanOrEqual(0.28);
          expect(va.get("--liquid-opacity")!).toBeGreaterThanOrEqual(0);
          expect(va.get("--liquid-opacity")!).toBeLessThanOrEqual(1 + 1e-12);
          if (a <= b) {
            expect(va.get("--liquid-opacity")!).toBeLessThanOrEqual(vb.get("--liquid-opacity")! + 1e-12);
          }
        },
      ),
    );
  });
});

describe("bug-fix property tests: liquid frame, wash & contrast hysteresis", () => {
  it("decodeLiquidFrame roundtrips valid frames and rejects bad magic or dimensions", () => {
    fc.assert(
      fc.property(
        fc.integer({ min: 1, max: 24 }),
        fc.integer({ min: 1, max: 24 }),
        fc.integer({ min: 0, max: 255 }),
        (w, h, seed) => {
          const pixels = new Uint8Array(w * h * 4);
          for (let i = 0; i < pixels.length; i++) pixels[i] = (seed + i) & 255;
          const framed = encodeLiquidFrame(w, h, pixels);
          const decoded = decodeLiquidFrame(framed, w, h);
          expect(decoded.length).toBe(pixels.length);
          expect(decoded[0]).toBe(pixels[0]);
          expect(decoded[decoded.length - 1]).toBe(pixels[pixels.length - 1]);

          expect(() => decodeLiquidFrame(framed, w + 1, h)).toThrow();
          const badMagic = framed.slice(0);
          new DataView(badMagic).setUint32(0, 0xdeadbeef, false);
          expect(() => decodeLiquidFrame(badMagic, w, h)).toThrow();
        },
      ),
    );
  });

  it("liquidWash stays in [0.34, 0.72] and is monotonic across uniform brightness", () => {
    fc.assert(
      fc.property(
        fc.integer({ min: 0, max: 255 }),
        fc.integer({ min: 0, max: 255 }),
        (a, b) => {
          const wa = liquidWash(makeUniformPixels(64, a, a, a));
          const wb = liquidWash(makeUniformPixels(64, b, b, b));
          expect(wa).toBeGreaterThanOrEqual(0.34);
          expect(wa).toBeLessThanOrEqual(0.72);
          if (a <= b) expect(wa).toBeLessThanOrEqual(wb);
        },
      ),
    );
  });

  it("liquidContrast enforces hysteresis band [0.56, 0.68) to prevent foreground flicker", () => {
    fc.assert(
      fc.property(
        fc.integer({ min: 0, max: 255 }),
        fc.constantFrom("dark", "light"),
        (luma, prev) => {
          const norm = luma / 255;
          const next = liquidContrast(makeUniformPixels(64, luma, luma, luma), prev);
          if (norm >= 0.68) expect(next).toBe("light");
          else if (norm < 0.56) expect(next).toBe("dark");
          else expect(next).toBe(prev);
        },
      ),
    );
  });
});

describe("bug-fix property tests: liquid loop concurrency & release", () => {
  it("never overlaps captures, always disposes captured frames, and releases after disable", async () => {
    await fc.assert(
      fc.asyncProperty(
        fc.array(fc.constantFrom("enable", "disable", "refresh", "tick"), { minLength: 1, maxLength: 20 }),
        async ops => {
          let nextRaf = 1;
          const rafs = new Map<number, (t: number) => void>();
          let inFlight = 0;
          let maxInFlight = 0;
          let captured = 0;
          let disposed = 0;
          let releases = 0;
          let clock = 1000;

          const loop = createLiquidLoop<number>({
            request: cb => { const id = nextRaf++; rafs.set(id, cb); return id; },
            cancel: id => { rafs.delete(id); },
            interval: () => 0,
            capture: async () => {
              inFlight++;
              maxInFlight = Math.max(maxInFlight, inFlight);
              const token = ++captured;
              await Promise.resolve();
              inFlight--;
              return token;
            },
            paint: () => {},
            dispose: () => { disposed++; },
            release: async () => { releases++; },
            fail: () => {},
          });

          let enabledAtLeastOnce = false;
          for (const op of ops) {
            if (op === "enable") { loop.setEnabled(true); enabledAtLeastOnce = true; }
            else if (op === "disable") loop.setEnabled(false);
            else if (op === "refresh") loop.refresh();
            else if (op === "tick") {
              clock += 16;
              const pending = [...rafs.entries()];
              rafs.clear();
              for (const [, cb] of pending) cb(clock);
            }
            await Promise.resolve();
            await Promise.resolve();
          }
          loop.destroy();
          await Promise.resolve();
          await Promise.resolve();
          await Promise.resolve();

          expect(maxInFlight).toBeLessThanOrEqual(1);
          expect(disposed).toBe(captured);
          if (enabledAtLeastOnce) expect(releases).toBeGreaterThanOrEqual(1);
        },
      ),
      { numRuns: 40 },
    );
  });
});

describe("bug-fix property tests: notch drag, surface & state machines", () => {
  it("createNotchDrag never allows overlapping sessions, ignores stale notices, and releases capture on cancel/finish", async () => {
    await fc.assert(
      fc.asyncProperty(
        fc.array(
          fc.oneof(
            fc.record({ type: fc.constant("start" as const), pid: fc.integer({ min: 1, max: 5 }), x: fc.integer({ min: 0, max: 500 }), y: fc.integer({ min: 0, max: 500 }) }),
            fc.record({ type: fc.constant("move" as const), pid: fc.integer({ min: 1, max: 5 }), x: fc.integer({ min: 0, max: 500 }), y: fc.integer({ min: 0, max: 500 }) }),
            fc.record({ type: fc.constant("end" as const), pid: fc.integer({ min: 1, max: 5 }), cancel: fc.boolean(), released: fc.boolean() }),
            fc.record({ type: fc.constant("cancel" as const) }),
            fc.record({ type: fc.constant("notice" as const), stale: fc.boolean(), active: fc.boolean(), finished: fc.boolean() }),
          ),
          { minLength: 1, maxLength: 25 },
        ),
        async actions => {
          const captured = new Set<number>();
          const notices: DragNotice[] = [];
          const capture = {
            setPointerCapture: (id: number) => { captured.add(id); },
            hasPointerCapture: (id: number) => captured.has(id),
            releasePointerCapture: (id: number) => { captured.delete(id); },
          };
          const drag = createNotchDrag({
            begin: async () => {},
            finish: async () => {},
            onStart: () => {},
            onNotice: e => notices.push(e),
            onState: () => {},
            fail: () => {},
          });

          for (const a of actions) {
            if (a.type === "start") {
              const wasActive = drag.sessionId !== null;
              const started = drag.start({ id: a.pid, x: a.x, y: a.y, capture });
              expect(started).toBe(!wasActive);
            } else if (a.type === "move") {
              drag.move(a.pid, a.x, a.y, 5);
            } else if (a.type === "end") {
              drag.end(a.pid, a.cancel, a.released);
            } else if (a.type === "cancel") {
              drag.cancel();
              expect(drag.sessionId).toBeNull();
              expect(drag.dragging).toBe(false);
              expect(drag.pressedPointerId).toBeNull();
              expect(captured.size).toBe(0);
            } else if (a.type === "notice") {
              const before = notices.length;
              const id = a.stale ? -999 : (drag.sessionId ?? -999);
              drag.notice({
                id,
                active: a.active,
                finished: a.finished,
                error: null,
                placement: { edge: "right", monitor_hint: null, offset: 0.5 },
              });
              if (a.stale || id === -999) {
                expect(notices.length).toBe(before);
              } else if (a.finished) {
                expect(drag.sessionId).toBeNull();
                expect(drag.dragging).toBe(false);
                expect(captured.size).toBe(0);
              }
            }
          }
          expect(drag.consumeClick(0)).toBe(false);
          drag.destroy();
          expect(captured.size).toBe(0);
          await drag.settled();
        },
      ),
      { numRuns: 50 },
    );
  });

  it("createNotchSurface deduplicates consecutive keys and never paints superseded revisions", async () => {
    await fc.assert(
      fc.asyncProperty(
        fc.array(
          fc.record({
            expanded: fc.boolean(),
            height: fc.integer({ min: 48, max: 560 }),
            target: fc.option(fc.integer({ min: 0, max: 400 }), { nil: null }),
          }),
          { minLength: 1, maxLength: 15 },
        ),
        async requests => {
          const painted: number[] = [];
          let sent = 0;
          const surface = createNotchSurface({
            send: async req => {
              sent++;
              await Promise.resolve();
              return { scale: req.revision } as unknown as NotchLayout;
            },
            paint: layout => { painted.push(layout.scale); },
            fail: () => {},
          });

          for (const r of requests) {
            surface.request({ ...r, providers: ["claude", "codex"] });
          }
          await surface.settled();
          expect(sent).toBeLessThanOrEqual(requests.length);
          for (let i = 1; i < painted.length; i++) {
            expect(painted[i]).toBeGreaterThan(painted[i - 1]);
          }
          surface.destroy();
        },
      ),
      { numRuns: 40 },
    );
  });

  it("reduceNotchState preserves settings/pin locks and clears removed providers", () => {
    const eventArb: fc.Arbitrary<NotchEvent> = fc.oneof(
      fc.record({ type: fc.constant("providers" as const), ids: fc.subarray(["claude", "codex", "grok", "agy"] as ProviderId[]) }),
      fc.record({ type: fc.constant("hover" as const), id: PROVIDER_ARB }),
      fc.record({ type: fc.constant("pin" as const), id: PROVIDER_ARB }),
      fc.constant({ type: "settings" as const }),
      fc.constant({ type: "update" as const }),
      fc.constant({ type: "leave" as const }),
      fc.constant({ type: "escape" as const }),
      fc.constant({ type: "reset" as const }),
    );
    fc.assert(
      fc.property(fc.array(eventArb, { minLength: 1, maxLength: 40 }), events => {
        let state = initialNotchState();
        for (const e of events) {
          const prev = state;
          state = reduceNotchState(state, e);
          if (e.type === "reset") {
            expect(state).toEqual(initialNotchState());
          }
          if (e.type === "providers" && prev.provider && !e.ids.includes(prev.provider)) {
            expect(state.provider).toBeNull();
            expect(state.pinned).toBe(false);
          }
          if ((e.type === "hover" || e.type === "leave") && (prev.pinned || prev.settings)) {
            expect(state).toEqual(prev);
          }
        }
      }),
    );
  });
});

describe("bug-fix property tests: model segments & token cache shares", () => {
  it("modelSegments sums shares to 100%, retains colors even for tiny fills, and rejects mismatched totals", () => {
    fc.assert(
      fc.property(
        fc.array(
          fc.record({
            model: fc.constantFrom("gpt-5-codex", "claude-4-5-sonnet", "gemini-2.5-pro", "gemini-3.8-flash-preview"),
            input: fc.integer({ min: 1, max: 1_000_000 }),
            output: fc.integer({ min: 1, max: 1_000_000 }),
          }),
          { minLength: 1, maxLength: 8 },
        ),
        rows => {
          const sumIn = rows.reduce((s, r) => s + r.input, 0);
          const sumOut = rows.reduce((s, r) => s + r.output, 0);
          const period: TokenPeriod = {
            models: rows.map(r => ({
              model: r.model,
              counts: { input: r.input, output: r.output, cache_read: 0, cache_write: 0, reasoning: 0 },
            })),
            totals: { input: sumIn, output: sumOut, cache_read: 0, cache_write: 0, reasoning: 0 },
          };
          const segs = modelSegments(period);
          expect(segs.length).toBeGreaterThan(0);
          const totalShare = segs.reduce((s, seg) => s + seg.share, 0);
          expect(Math.abs(totalShare - 100)).toBeLessThan(1e-6);
          for (const seg of segs) {
            expect(seg.lightness).toBeGreaterThanOrEqual(48 - 1e-9);
            expect(seg.lightness).toBeLessThanOrEqual(80 + 1e-9);
            expect(seg.color).toContain("color-mix(");
          }

          const mismatched: TokenPeriod = {
            ...period,
            totals: { ...period.totals, input: sumIn + 1 },
          };
          expect(modelSegments(mismatched)).toEqual([]);
        },
      ),
    );
  });

  it("cacheReadPercent and tokenTotal respect safe non-negative bounds", () => {
    fc.assert(
      fc.property(
        fc.integer({ min: 0, max: 10_000_000 }),
        fc.integer({ min: 0, max: 10_000_000 }),
        fc.integer({ min: 0, max: 10_000_000 }),
        (input, cacheRead, output) => {
          const c: TokenCounts = { input, cache_read: cacheRead, cache_write: null, output, reasoning: null };
          expect(tokenTotal(c)).toBe(input + output);
          const pct = cacheReadPercent(c);
          if (input === 0 || cacheRead > input) {
            expect(pct).toBeNull();
          } else {
            expect(pct!).toBeGreaterThanOrEqual(0);
            expect(pct!).toBeLessThanOrEqual(100);
          }
          expect(formatTokens(input)).toContain("Tok");
        },
      ),
    );
  });
});

describe("implicit invariants regressions", () => {
  it("formatPct, formatTokenPercent, and opacity helpers never emit NaN or Infinity", () => {
    expect(formatPct(Number.POSITIVE_INFINITY)).toBe("—");
    expect(formatPct(-5, false, true)).toBe("—");
    expect(formatTokenPercent(Number.NaN)).toBe("—");
    expect(formatTokenPercent(Number.POSITIVE_INFINITY)).toBe("—");
    expect(Number.isFinite(opacityToPct(Number.NaN))).toBe(true);
    const vars = new Map<string, string>();
    const el = { style: { setProperty: (k: string, v: string) => vars.set(k, v) } } as unknown as HTMLElement;
    applyPanelOpacity(el, Number.NaN);
    expect(vars.get("--panel-opacity")).not.toBe("NaN");
  });

  it("createLiquidLoop does not call release after paint following rapid toggle", async () => {
    let resolveRelease!: () => void;
    let releaseCalls = 0;
    let paintCalls = 0;
    let rafCb: ((t: number) => void) | null = null;
    const loop = createLiquidLoop({
      interval: () => 16,
      request: cb => { rafCb = cb; return 1; },
      cancel: () => { rafCb = null; },
      capture: async () => ({ ok: true }),
      paint: () => { paintCalls++; },
      dispose: () => {},
      release: async () => {
        releaseCalls++;
        if (releaseCalls === 1) await new Promise<void>(r => { resolveRelease = r; });
      },
      fail: () => {},
    });
    loop.setEnabled(true);
    loop.setEnabled(false);
    loop.setEnabled(true);
    loop.setEnabled(false);
    resolveRelease();
    await new Promise(r => setTimeout(r, 10));
    expect(releaseCalls).toBe(2);
    loop.setEnabled(true);
    (rafCb as ((t: number) => void) | null)?.(100);
    await new Promise(r => setTimeout(r, 10));
    expect(paintCalls).toBe(1);
    expect(releaseCalls).toBe(2);
    loop.destroy();
  });

  it("createNotchDrag cleans up sessionId on setPointerCapture throw and finish failure", async () => {
    const failed = vi.fn();
    const finishSpy = vi.fn().mockRejectedValueOnce(new Error("finish failed"));
    const drag = createNotchDrag({
      begin: async () => {},
      finish: finishSpy,
      onStart: () => {},
      onState: () => {},
      onNotice: () => {},
      fail: failed,
    });
    const throwingCapture = {
      setPointerCapture: () => { throw new Error("NotFoundError"); },
      hasPointerCapture: () => false,
      releasePointerCapture: () => {},
    };
    expect(drag.start({ id: 1, x: 0, y: 0, capture: throwingCapture })).toBe(false);
    expect(drag.sessionId).toBeNull();

    const okCapture = {
      setPointerCapture: () => {},
      hasPointerCapture: () => false,
      releasePointerCapture: () => {},
    };
    expect(drag.start({ id: 2, x: 0, y: 0, capture: okCapture })).toBe(true);
    drag.end(2, false, true);
    await drag.settled();
    expect(drag.sessionId).toBeNull();
    expect(failed).toHaveBeenCalled();
  });

  it("createNotchSurface sync invalidates stale in-flight responses", async () => {
    let resolveSend!: (l: NotchLayout) => void;
    const painted: NotchLayout[] = [];
    const surface = createNotchSurface({
      send: () => new Promise<NotchLayout>(r => { resolveSend = r; }),
      paint: l => painted.push(l),
      fail: () => {},
    });
    surface.request({ expanded: true, height: 200, target: null, providers: ["claude"] });
    await Promise.resolve();
    surface.sync();
    resolveSend({} as NotchLayout);
    await surface.settled();
    expect(painted).toHaveLength(0);
  });

  it("createUpdateController clamps negative progress and preserves ready on stray not-available", async () => {
    const listeners = new Map<string, (ev: { payload: unknown }) => void>();
    const ctrl = createUpdateController({
      check: async () => false,
      listen: async (ev, h) => { listeners.set(ev, h as (ev: { payload: unknown }) => void); return () => {}; },
      schedule: () => () => {},
      reportError: () => {},
    });
    let latest: { phase: string; hint: string } = { phase: "", hint: "" };
    ctrl.subscribe(s => { latest = { phase: s.phase, hint: s.hint }; });
    await Promise.resolve();
    listeners.get("update-download-progress")?.({ payload: { version: "1.0.0", chunk_len: 0, content_length: 100, received: -10 } });
    expect(latest.hint).toBe("0% 다운로드");
    listeners.get("update-ready")?.({ payload: { current_version: "0.9.0", version: "1.0.0" } });
    expect(latest.phase).toBe("ready");
    listeners.get("update-not-available")?.({ payload: undefined });
    expect(latest.phase).toBe("ready");
    ctrl.destroy();
  });
});
