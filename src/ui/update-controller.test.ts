import { afterEach, describe, expect, it, vi } from "vitest";
import { createUpdateController, type UpdateState } from "./update-controller";

function deferred<T>() {
  let resolve!: (v: T) => void, reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

function setup(pending = false) {
  const handlers = new Map<string, (e: { payload: unknown }) => void>();
  const subs: Array<ReturnType<typeof deferred<() => void>>> = [];
  const unlisten = vi.fn(), check = vi.fn<() => Promise<boolean>>().mockResolvedValue(false), reportError = vi.fn();
  const states: UpdateState[] = [];
  const controller = createUpdateController({
    check, reportError,
    listen: (ev, h) => {
      handlers.set(ev, h as (e: { payload: unknown }) => void);
      if (!pending) return Promise.resolve(unlisten);
      const d = deferred<() => void>(); subs.push(d); return d.promise;
    },
    schedule: (cb, ms) => { const t = setTimeout(cb, ms); return () => clearTimeout(t); },
  });
  controller.subscribe(s => states.push(s));
  return { controller, check, subs, unlisten, reportError, states, state: () => states[states.length - 1], emit: (e: string, p: unknown = null) => handlers.get(e)!({ payload: p }) };
}

afterEach(() => vi.useRealTimers());

describe("update controller", () => {
  it("handles ready state, late progress, capped progress, duplicate check suppression, and retry", async () => {
    const h = setup(), chk = deferred<boolean>();
    h.check.mockReturnValue(chk.promise);
    const act = h.controller.action();
    h.emit("update-available", { current_version: "1.0", version: "2.0" });
    h.emit("update-ready", { current_version: "1.0", version: "2.0" });
    h.emit("update-download-progress", { version: "2.0", received: 50, content_length: 100, chunk_len: 50 });
    await h.controller.action();
    expect(h.check).toHaveBeenCalledTimes(1);
    chk.resolve(true); await act;
    expect(h.state()).toMatchObject({ phase: "ready", version: "2.0", hint: "준비 완료", busy: false });

    h.check.mockRejectedValueOnce(new Error("restart failed")).mockResolvedValueOnce(true);
    await h.controller.action();
    expect(h.state()).toMatchObject({ phase: "ready", version: "2.0", error: "restart failed" });
    await h.controller.action();
    expect(h.state()).toMatchObject({ phase: "ready", error: "" });
    h.controller.destroy();

    const h2 = setup();
    h2.emit("update-download-progress", { version: "2.0", received: 100, content_length: 100, chunk_len: 100 });
    expect(h2.state()).toMatchObject({ phase: "downloading", hint: "99% 다운로드" });
    await h2.controller.action();
    expect(h2.check).not.toHaveBeenCalled();
    h2.controller.destroy();
  });

  it("recovers from errors, resets feedback timers, and disposes cleanly", async () => {
    vi.useFakeTimers();
    const h = setup();
    h.emit("update-available", { current_version: "1.0", version: "2.0" });
    h.emit("update-failed", "network unavailable");
    expect(h.state()).toMatchObject({ phase: "idle", error: "network unavailable" });
    await h.controller.action();
    expect(h.state()).toMatchObject({ phase: "idle", checked: true, error: "", hint: "최신 버전" });
    expect(vi.getTimerCount()).toBe(1);
    vi.advanceTimersByTime(2500);
    expect(h.state().checked).toBe(false);
    await h.controller.action();
    h.controller.destroy(); h.controller.destroy();
    expect(vi.getTimerCount()).toBe(0);
    expect(h.unlisten).toHaveBeenCalledTimes(5);

    const h2 = setup(true), chk = deferred<boolean>();
    h2.check.mockReturnValue(chk.promise);
    const act = h2.controller.action();
    h2.controller.destroy();
    const count = h2.states.length;
    h2.emit("update-ready", { current_version: "1.0", version: "2.0" });
    h2.subs[0].reject(new Error("registration failed"));
    for (const s of h2.subs.slice(1)) s.resolve(h2.unlisten);
    chk.resolve(false); await act;
    expect(h2.unlisten).toHaveBeenCalledTimes(4);
    expect(h2.reportError).toHaveBeenCalledWith("update-available subscription failed", expect.any(Error));
    expect(h2.states).toHaveLength(count);
  });
});
