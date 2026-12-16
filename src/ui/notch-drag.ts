import type { NotchLayout, NotchPlacement } from "./types.ts";
import { logCaptureEvent } from "./capture-log.ts";
import { invoke } from "@tauri-apps/api/core";

export interface DragNotice {
  id: number; active: boolean; finished: boolean; placement: NotchPlacement; error: string | null;
}
type PointerCapture = Pick<Element, "setPointerCapture" | "hasPointerCapture" | "releasePointerCapture">;
interface DragHandlers {
  begin: (id: number) => Promise<void>;
  finish: (id: number, cancel: boolean) => Promise<void>;
  onStart: () => void;
  onNotice: (event: DragNotice) => void;
  onState: (state: { armed: boolean; dragging: boolean }) => void;
  fail: (error: unknown) => void;
}

export function createNotchDrag(handlers: DragHandlers) {
  let sessionId: number | null = null, nextId = Date.now(), pressed: number | null = null;
  let captured: { element: PointerCapture; id: number } | null = null;
  let start = { x: 0, y: 0 }, suppressClick = false, armed = false, dragging = false, disposed = false;
  let chain: Promise<void> = Promise.resolve();
  const paint = () => handlers.onState({ armed, dragging });
  const releaseCapture = () => {
    const prev = captured; captured = null;
    try {
      if (prev?.element.hasPointerCapture(prev.id)) {
        logCaptureEvent("POINTER", `releasePointerCapture id=${prev.id}`);
        prev.element.releasePointerCapture(prev.id);
      }
    } catch (e) { logCaptureEvent("POINTER", `releasePointerCapture error: ${e}`); }
  };
  const finish = (cancel: boolean) => {
    const id = sessionId;
    if (id !== null) {
      chain = chain.then(() => {
        if (sessionId !== id && !cancel) return;
        return handlers.finish(id, cancel);
      }).catch(error => {
        if (sessionId === id) { sessionId = pressed = null; releaseCapture(); armed = dragging = false; paint(); }
        handlers.fail(error);
      });
    }
  };
  return {
    get sessionId() { return sessionId; },
    get dragging() { return dragging; },
    get pressedPointerId() { return pressed; },
    cancel() {
      if (sessionId === null && pressed === null) return;
      logCaptureEvent("DRAG", `cancel() called (sessionId=${sessionId}, pressed=${pressed})`);
      armed = dragging = false; pressed = null;
      releaseCapture(); paint(); finish(true); sessionId = null;
      void invoke("release_liquid_backdrop");
      void invoke("yield_notch_focus", { forwardEscape: false });
    },
    start(pointer: { id: number; x: number; y: number; capture: PointerCapture }): boolean {
      if (disposed || sessionId !== null) return false;
      const id = ++nextId;
      sessionId = id; pressed = pointer.id; suppressClick = false; start = { x: pointer.x, y: pointer.y };
      handlers.onStart();
      captured = { element: pointer.capture, id: pointer.id };
      logCaptureEvent("DRAG", `start() sessionId=${id} pointerId=${pointer.id} acquired setPointerCapture`);
      try {
        captured.element.setPointerCapture(pointer.id);
      } catch (error) {
        sessionId = pressed = null; captured = null;
        handlers.fail(error);
        return false;
      }
      chain = chain.then(() => handlers.begin(id)).catch(error => {
        if (sessionId === id) { sessionId = pressed = null; releaseCapture(); armed = false; paint(); }
        handlers.fail(error);
      });
      return true;
    },
    move(pointerId: number, x: number, y: number, threshold: number) {
      if (pointerId === pressed && Math.hypot(x - start.x, y - start.y) >= threshold) {
        suppressClick = armed = true; paint();
      }
    },
    end(pointerId: number, cancel: boolean, released = false) {
      if (pointerId !== pressed) return;
      if (released) pressed = null;
      armed = false; paint(); finish(cancel);
      if (released) void invoke("yield_notch_focus", { forwardEscape: false });
    },
    finish,
    notice(event: DragNotice) {
      if (disposed || event.id !== sessionId) return;
      if (event.active) suppressClick = true;
      dragging = event.active && !event.finished;
      if (event.finished) { armed = false; sessionId = pressed = null; releaseCapture(); }
      paint();
      handlers.onNotice(event);
    },
    consumeClick(detail: number) { const suppress = suppressClick && detail !== 0; suppressClick = false; return suppress; },
    settled: () => chain,
    destroy() {
      if (disposed) return;
      finish(true); disposed = true; sessionId = pressed = null; releaseCapture(); armed = dragging = false; paint();
    },
  };
}

export function mountNotchDrag(
  rail: HTMLElement,
  getLayout: () => NotchLayout | undefined,
  handlers: Omit<DragHandlers, "onState">,
) {
  const events = new AbortController();
  const opts = { signal: events.signal };
  let snapTimer: ReturnType<typeof setTimeout> | null = null, wasDragging = false;
  const triggerSnapSlosh = () => {
    rail.classList.remove("is-snapped");
    void rail.offsetWidth;
    rail.classList.add("is-snapped");
    if (snapTimer) clearTimeout(snapTimer);
    snapTimer = setTimeout(() => rail.classList.remove("is-snapped"), 450);
  };
  const drag = createNotchDrag({
    ...handlers,
    onNotice: event => {
      if (event.finished) {
        void invoke("release_liquid_backdrop");
        void invoke("yield_notch_focus", { forwardEscape: false });
        if (wasDragging) { triggerSnapSlosh(); wasDragging = false; }
      }
      handlers.onNotice(event);
    },
    onState: ({ armed, dragging }) => {
      rail.classList.toggle("is-drag-armed", armed);
      rail.classList.toggle("is-dragging", dragging);
      if (dragging) wasDragging = true;
    },
  });
  const cancelDrag = () => { wasDragging = false; drag.cancel(); };

  rail.addEventListener("pointerdown", e => {
    if (e.button === 0 && getLayout()) drag.start({ id: e.pointerId, x: e.screenX, y: e.screenY, capture: e.target as Element });
  }, opts);
  rail.addEventListener("pointermove", e => {
    const l = getLayout();
    if (l) drag.move(e.pointerId, e.screenX, e.screenY, l.metrics.drag_threshold);
  }, opts);
  rail.addEventListener("pointerup", e => drag.end(e.pointerId, false, true), opts);
  rail.addEventListener("pointercancel", () => cancelDrag(), opts);
  rail.addEventListener("lostpointercapture", e => { if (drag.pressedPointerId === e.pointerId) cancelDrag(); }, opts);
  window.addEventListener("blur", () => { if (drag.pressedPointerId !== null) cancelDrag(); }, opts);
  window.addEventListener("keydown", e => {
    if (e.key === "Escape" || e.key === "PrintScreen") {
      cancelDrag();
      (typeof document !== "undefined" ? (document.activeElement as HTMLElement | null) : null)?.blur();
      void invoke("yield_notch_focus", { forwardEscape: e.key === "Escape" });
    } else if (e.key === "Alt" || (e.altKey && e.key === "`")) {
      void invoke("yield_notch_focus", { forwardEscape: false });
    }
  }, { ...opts, capture: true });
  rail.addEventListener("click", e => {
    if (drag.consumeClick(e.detail)) { e.preventDefault(); e.stopImmediatePropagation(); }
  }, { ...opts, capture: true });

  return {
    get sessionId() { return drag.sessionId; },
    get dragging() { return drag.dragging; },
    cancel: cancelDrag, finish: drag.finish, notice: drag.notice,
    destroy() {
      events.abort();
      if (snapTimer) clearTimeout(snapTimer);
      rail.classList.remove("is-snapped");
      drag.destroy();
    },
  };
}
