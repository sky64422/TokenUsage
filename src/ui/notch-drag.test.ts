import { describe, expect, it, vi } from "vitest";
const { invoke } = vi.hoisted(() => ({ invoke: vi.fn().mockResolvedValue(undefined) }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
import { createNotchDrag, mountNotchDrag, type DragNotice } from "./notch-drag";

function fixture(begin: (id: number) => Promise<void> = async () => {}) {
  const finished: Array<[number, boolean]> = [], notices: DragNotice[] = [], errors: unknown[] = [], captured = new Set<number>();
  const capture = {
    setPointerCapture: (id: number) => { captured.add(id); },
    hasPointerCapture: (id: number) => captured.has(id),
    releasePointerCapture: (id: number) => { captured.delete(id); },
  };
  const drag = createNotchDrag({
    begin, finish: async (id, c) => { finished.push([id, c]); },
    onStart: () => {}, onNotice: e => notices.push(e), onState: () => {}, fail: e => errors.push(e),
  });
  const start = () => drag.start({ id: 7, x: 100, y: 100, capture });
  const notice = (id: number, active: boolean, done: boolean): DragNotice => ({
    id, active, finished: done, error: null, placement: { edge: "right", monitor_hint: null, offset: 0.5 },
  });
  return { drag, start, captured, finished, notices, errors, notice };
}

describe("notch drag lifecycle", () => {
  it("queues cancellation behind native begin and releases capture on completion", async () => {
    let resolve!: () => void;
    const f = fixture(() => new Promise(done => { resolve = done; }));
    f.start(); const id = f.drag.sessionId!;
    f.drag.finish(true); await Promise.resolve();
    expect(f.finished).toEqual([]);
    resolve(); await f.drag.settled();
    expect(f.finished).toEqual([[id, true]]);
    expect(f.captured.has(7)).toBe(true);
    f.drag.notice(f.notice(id, true, true));
    expect(f.captured.size).toBe(0);
    expect(f.drag.sessionId).toBeNull();
    expect(f.drag.dragging).toBe(false);
  });

  it("cleans up failed begin and ignores stale completions", async () => {
    const fail = fixture(async () => { throw new Error("begin failed"); });
    fail.start(); await fail.drag.settled();
    expect(fail.errors).toHaveLength(1);
    expect(fail.captured.size).toBe(0);
    expect(fail.start()).toBe(true);
    await fail.drag.settled();

    const f = fixture(); f.start(); const old = f.drag.sessionId!;
    f.drag.notice(f.notice(old, true, true));
    f.start(); const cur = f.drag.sessionId;
    f.drag.notice(f.notice(old, true, true));
    expect(f.drag.sessionId).toBe(cur);
    expect(f.notices).toHaveLength(1);
    await f.drag.settled();
  });

  it("handles click suppression, disposal, cancel, and focus/backdrop release", async () => {
    const f = fixture(); f.start();
    f.drag.move(7, 102, 100, 5); expect(f.drag.consumeClick(1)).toBe(false);
    f.drag.move(99, 140, 100, 5); expect(f.drag.consumeClick(1)).toBe(false);
    f.drag.move(7, 103, 104, 5); expect(f.drag.consumeClick(1)).toBe(true); expect(f.drag.consumeClick(1)).toBe(false);
    f.drag.move(7, 108, 100, 5); expect(f.drag.consumeClick(0)).toBe(false);

    invoke.mockClear(); const id = f.drag.sessionId!;
    f.drag.cancel();
    expect(f.captured.size).toBe(0); expect(f.drag.sessionId).toBeNull();
    expect(invoke).toHaveBeenCalledWith("release_liquid_backdrop");
    expect(invoke).toHaveBeenCalledWith("yield_notch_focus", { forwardEscape: false });
    await f.drag.settled(); expect(f.finished).toEqual([[id, true]]);

    const d = fixture(); d.start(); const did = d.drag.sessionId!;
    d.drag.destroy();
    expect(d.captured.size).toBe(0); expect(d.start()).toBe(false);
    d.drag.notice(d.notice(did, true, false)); expect(d.notices).toEqual([]);
    await d.drag.settled(); expect(d.finished).toEqual([[did, true]]);
  });

  it("plays release snap animation and handles Escape/PrintScreen in mountNotchDrag", async () => {
    const listeners: Record<string, (e: any) => void> = {}, winListeners: Record<string, (e: any) => void> = {};
    const captured = new Set<number>(), classes = new Set<string>();
    vi.stubGlobal("window", { addEventListener: (t: string, h: (e: any) => void) => { winListeners[t] = h; } });
    const rail = {
      offsetWidth: 64,
      addEventListener: (t: string, h: (e: any) => void) => { listeners[t] = h; },
      setPointerCapture: (id: number) => captured.add(id),
      hasPointerCapture: (id: number) => captured.has(id),
      releasePointerCapture: (id: number) => captured.delete(id),
      classList: {
        toggle: (n: string, v: boolean) => v ? classes.add(n) : classes.delete(n),
        add: (n: string) => classes.add(n), remove: (n: string) => classes.delete(n),
      },
    } as unknown as HTMLElement;
    const finish = vi.fn(async () => {});
    const drag = mountNotchDrag(rail, () => ({ metrics: { drag_threshold: 5 } } as any), {
      begin: async () => {}, finish, onStart: () => {}, onNotice: () => {}, fail: () => {},
    });
    const mkNotice = (id: number, active: boolean, finished: boolean): DragNotice =>
      ({ id, active, finished, error: null, placement: { edge: "right", monitor_hint: null, offset: 0.5 } });

    listeners.pointerdown({ button: 0, pointerId: 7, screenX: 100, screenY: 100, target: rail });
    const id = drag.sessionId!;
    drag.notice(mkNotice(id, true, false));
    listeners.pointerup({ pointerId: 7 });
    listeners.lostpointercapture({ pointerId: 7, buttons: 0 });
    drag.notice(mkNotice(id, true, true));
    expect(classes.has("is-snapped")).toBe(true);
    await Promise.resolve(); await Promise.resolve();
    expect(finish).not.toHaveBeenCalledWith(id, true);

    classes.delete("is-snapped");
    listeners.pointerdown({ button: 0, pointerId: 7, screenX: 100, screenY: 100, target: rail });
    drag.notice(mkNotice(drag.sessionId!, true, false));
    listeners.lostpointercapture({ pointerId: 7, buttons: 1 });
    expect(drag.sessionId).toBeNull();
    listeners.pointerdown({ button: 0, pointerId: 7, screenX: 100, screenY: 100, target: rail });
    drag.notice(mkNotice(drag.sessionId!, false, true));
    expect(classes.has("is-snapped")).toBe(false);

    invoke.mockClear(); winListeners.keydown({ key: "Escape" });
    expect(invoke).toHaveBeenCalledWith("yield_notch_focus", { forwardEscape: true });
    invoke.mockClear(); winListeners.keydown({ key: "PrintScreen" });
    expect(invoke).toHaveBeenCalledWith("yield_notch_focus", { forwardEscape: false });
    drag.destroy(); vi.unstubAllGlobals();
  });
});
