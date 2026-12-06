import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
import { mountLiquidGlass } from "./liquid-glass";

class MockEl extends EventTarget {
  dataset: Record<string, string> = {};
  hidden = false; className = ""; classes = new Set<string>();
  classList = {
    contains: (n: string) => this.classes.has(n),
    toggle: (n: string, f?: boolean) => { if (f ?? !this.classes.has(n)) this.classes.add(n); else this.classes.delete(n); },
  };
  children: MockEl[] = [];
  style: Record<string, any> = {
    setProperty: (k: string, v: string) => { this.style[k] = v; },
    getPropertyValue: (k: string) => this.style[k] ?? "",
  };
  width = 0; height = 0; offsetWidth = 0; offsetHeight = 0; offsetLeft = 0; offsetTop = 0;
  offsetParent: MockEl | null = null;
  rect = { x: 10, y: 20, width: 64, height: 300 };
  setAttribute() {}
  append(...n: MockEl[]) { this.children.push(...n); }
  prepend(...n: MockEl[]) { this.children.unshift(...n); }
  before(...n: MockEl[]) { this.children.push(...n); }
  querySelector() { return { before: (...n: MockEl[]) => this.children.push(...n), removeAttribute: () => {} }; }
  querySelectorAll() { return []; }
  remove() { this.hidden = true; }
  getBoundingClientRect() { return this.rect; }
  getContext() {
    return {
      putImageData: vi.fn(), drawImage: vi.fn(),
      getImageData: () => ({ data: new Uint8ClampedArray(16) }),
      createImageData: () => ({ data: new Uint8ClampedArray(16) }),
      setTransform: vi.fn(), resetTransform: vi.fn(), fill: vi.fn(), beginPath: vi.fn(), roundRect: vi.fn(),
    };
  }
}

const settle = async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); };
const emptyCapture = (cmd: string) => Promise.resolve(cmd === "capture_liquid_backdrop" ? new ArrayBuffer(0) : undefined);

function fixture() {
  const shell = new MockEl(), rail = new MockEl(), detail = new MockEl();
  shell.dataset.theme = "liquid";
  rail.dataset.edge = "right";
  const renderer = mountLiquidGlass(shell as unknown as HTMLElement, rail as unknown as HTMLElement, detail as unknown as HTMLElement);
  return { shell, rail, detail, renderer };
}

function stubManualRaf() {
  let cb!: (t: number) => void;
  const req = vi.fn((fn: (t: number) => void) => { cb = fn; return 1; });
  vi.stubGlobal("requestAnimationFrame", req);
  return { req, tick: (t: number) => cb(t), hasCb: () => Boolean(cb) };
}

beforeEach(() => {
  vi.stubGlobal("document", Object.assign(new EventTarget(), {
    hidden: false, createElement: () => new MockEl(), createElementNS: () => new MockEl(),
  }));
  vi.stubGlobal("window", new EventTarget());
  vi.stubGlobal("devicePixelRatio", 2);
  vi.stubGlobal("innerWidth", 1920);
  vi.stubGlobal("innerHeight", 1080);
  vi.stubGlobal("requestAnimationFrame", vi.fn(cb => { setTimeout(cb, 1); return 1; }));
  vi.stubGlobal("cancelAnimationFrame", vi.fn());
  vi.stubGlobal("matchMedia", () => ({ matches: false }));
  vi.stubGlobal("getComputedStyle", () => ({ display: "block", visibility: "visible", borderRadius: "16px", getPropertyValue: () => "1" }));
  const Obs = class { observe() {} disconnect() {} };
  vi.stubGlobal("MutationObserver", Obs);
  vi.stubGlobal("ResizeObserver", Obs);
  invoke.mockReset();
});
afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks(); });

describe("Liquid desktop capture lifecycle", () => {
  it("rechecks a pending frame hint after an intervening regular capture", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    try {
      const raf = stubManualRaf();
      invoke.mockImplementation(emptyCapture);
      const { renderer, detail } = fixture(); detail.hidden = true;
      renderer.setEnabled(true); raf.tick(performance.now());
      await vi.advanceTimersByTimeAsync(0);
      renderer.refresh();
      await vi.advanceTimersByTimeAsync(15);
      raf.tick(performance.now() + 2);
      await vi.advanceTimersByTimeAsync(0);
      raf.req.mockClear();
      await vi.advanceTimersByTimeAsync(1);
      expect(raf.req).not.toHaveBeenCalled();
      renderer.destroy();
    } finally { vi.useRealTimers(); }
  });

  it("captures real blur support without changing logical surface requests", async () => {
    const raf = stubManualRaf();
    invoke.mockImplementation(emptyCapture);
    const { renderer, detail } = fixture();
    renderer.setEnabled(true); raf.tick(performance.now()); await settle();
    expect(invoke).toHaveBeenCalledWith("capture_liquid_backdrop", expect.objectContaining({ surface: 0, width: 128, height: 600, padding: 84, cachePadding: 144, activeSurfaces: 3 }));
    expect(invoke).toHaveBeenCalledWith("capture_liquid_backdrop", expect.objectContaining({ surface: 1, padding: 144 }));
    detail.hidden = true; invoke.mockClear(); renderer.relayout(); raf.tick(performance.now() + 20); await settle();
    expect(invoke).toHaveBeenCalledWith("capture_liquid_backdrop", expect.objectContaining({ surface: 0, activeSurfaces: 1 }));
    expect(invoke).not.toHaveBeenCalledWith("capture_liquid_backdrop", expect.objectContaining({ surface: 1 }));
    renderer.destroy();
  });

  it("coalesces pixel-arrival hints within one 60 Hz interval", async () => {
    vi.useFakeTimers();
    try {
      const raf = stubManualRaf();
      invoke.mockImplementation(emptyCapture);
      const { renderer, detail } = fixture(); detail.hidden = true;
      renderer.setEnabled(true); raf.tick(performance.now()); await vi.advanceTimersByTimeAsync(0);
      raf.req.mockClear();
      for (let i = 0; i < 100; i++) renderer.refresh();
      await vi.advanceTimersByTimeAsync(17);
      expect(raf.req).toHaveBeenCalledTimes(1);
      renderer.destroy();
    } finally { vi.useRealTimers(); }
  });

  it("leaves base material visible when native capture is unavailable", async () => {
    const raf = stubManualRaf();
    const error = new Error("WGC borderless access denied");
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    invoke.mockImplementation(cmd => cmd === "capture_liquid_backdrop" ? Promise.reject(error) : Promise.resolve());
    const { renderer, shell, rail } = fixture();
    renderer.setEnabled(true); raf.tick(performance.now()); await settle();
    expect(shell.dataset.liquidStatus).toBe("unavailable");
    expect(rail.hidden).toBe(false);
    expect(rail.children.every(l => l.hidden)).toBe(true);
    expect(invoke).toHaveBeenCalledWith("destroy_liquid_backdrop");
    expect(logged).toHaveBeenCalledWith("Liquid backdrop:", error);
    renderer.destroy();
  });

  it("discards in-flight drag image when rail orientation changes", async () => {
    vi.stubGlobal("ImageData", class { constructor(public data: Uint8ClampedArray, public width: number, public height: number) {} });
    const raf = stubManualRaf();
    let finish!: (data: ArrayBuffer) => void;
    let requested!: { width: number; height: number };
    invoke.mockImplementation((cmd, args) => cmd === "capture_liquid_backdrop"
      ? (requested = args, new Promise(res => { finish = res; })) : Promise.resolve());
    const { renderer, rail, detail, shell } = fixture();
    detail.hidden = true; rail.classList.toggle("is-dragging", true);
    renderer.setEnabled(true); raf.tick(performance.now());
    rail.dataset.edge = "top"; rail.rect = { x: 0, y: 0, width: 300, height: 64 };
    renderer.relayout();
    const data = new ArrayBuffer(12 + requested.width * requested.height * 4);
    new Uint8Array(data).set([76, 81, 48, 49]);
    new DataView(data).setUint32(4, requested.width, true);
    new DataView(data).setUint32(8, requested.height, true);
    finish(data); await settle();
    expect(shell.dataset.liquidStatus).toBeUndefined();
    renderer.destroy();
  });

  it("mounts canvas layers, handles disable/visibility, and destroys native resources", async () => {
    invoke.mockImplementation(emptyCapture);
    const { renderer, shell, rail, detail } = fixture();
    expect(shell.children.length).toBeGreaterThan(0);
    expect(rail.children.length).toBeGreaterThan(0);
    expect(detail.children.length).toBeGreaterThan(0);
    renderer.setEnabled(false); renderer.setVisible(false); await settle();
    expect(shell.dataset.liquidStatus).toBeUndefined();
    renderer.setVisible(true); renderer.setEnabled(true); await settle();
    renderer.destroy(); await settle();
    expect(invoke.mock.calls.some(([c]) => c === "destroy_liquid_backdrop")).toBe(true);
  });

  it("releases capture on static frames, pointer/blur events, and uses layout dimensions", async () => {
    let now = 1000;
    vi.stubGlobal("performance", { now: () => now });
    const raf = stubManualRaf();
    invoke.mockImplementation(emptyCapture);
    const { renderer, rail, detail } = fixture();
    detail.offsetWidth = 260; detail.offsetHeight = 400;
    detail.rect = { x: 1614, y: 100, width: 213, height: 400 };
    renderer.setEnabled(true); raf.tick(now); await settle();
    const first = invoke.mock.calls.find(([c, a]) => c === "capture_liquid_backdrop" && a?.surface === 1);
    expect(first?.[1]).toMatchObject({ width: 520, height: 800, generation: 2, dragging: false });
    expect(invoke).toHaveBeenCalledWith("release_liquid_backdrop");

    invoke.mockClear(); now += 50; detail.rect = { x: 1608, y: 100, width: 240, height: 400 };
    raf.tick(now); await settle();
    expect(invoke.mock.calls.find(([c, a]) => c === "capture_liquid_backdrop" && a?.surface === 1)?.[1]).toMatchObject({ width: 520, height: 800, generation: 2 });

    now += 2500; raf.tick(now); await settle();
    invoke.mockClear();
    rail.dispatchEvent(new Event("pointerenter")); raf.tick(now); await settle();
    expect(invoke.mock.calls.some(([c]) => c === "capture_liquid_backdrop")).toBe(true);

    invoke.mockClear();
    window.dispatchEvent(new Event("pointerdown")); raf.tick(now); await settle();
    expect(invoke.mock.calls.some(([c]) => c === "capture_liquid_backdrop")).toBe(true);

    invoke.mockClear();
    window.dispatchEvent(new Event("blur")); await settle();
    expect(invoke).toHaveBeenCalledWith("release_liquid_backdrop");
    expect(invoke.mock.calls.some(([c]) => c === "capture_liquid_backdrop")).toBe(false);
    renderer.destroy();
  });

  it("keeps live rail capture and filter during drag, then refreshes on release", async () => {
    let now = 1000;
    vi.stubGlobal("performance", { now: () => now });
    const raf = stubManualRaf();
    invoke.mockImplementation(emptyCapture);
    let changed!: () => void;
    vi.stubGlobal("MutationObserver", class { constructor(cb: (r: never[]) => void) { changed = () => cb([]); } observe() {} disconnect() {} });
    const { renderer, rail } = fixture();
    renderer.setEnabled(true); raf.tick(now); await settle();
    invoke.mockClear();
    const filter = rail.children[0].children[0].style.filter;
    rail.classList.toggle("is-dragging", true); changed(); now += 34; raf.tick(now); await settle();
    expect(rail.children[0].children[0].style.filter).toBe(filter);
    expect(invoke).toHaveBeenCalledWith("capture_liquid_backdrop", expect.objectContaining({ dragging: true, surface: 0 }));
    expect(invoke).not.toHaveBeenCalledWith("capture_liquid_backdrop", expect.objectContaining({ surface: 1 }));
    expect(invoke).not.toHaveBeenCalledWith("destroy_liquid_backdrop");
    invoke.mockClear();
    rail.classList.toggle("is-dragging", false); changed(); await settle();
    now += 16; raf.tick(now); await settle();
    expect(invoke).toHaveBeenCalledWith("capture_liquid_backdrop", expect.objectContaining({ dragging: false }));
    renderer.destroy();
  });

  it("locks canvas pixel size and compensates position shifts before resized capture paints", async () => {
    vi.stubGlobal("ImageData", class { constructor(public data: Uint8ClampedArray, public width: number, public height: number) {} });
    const raf = stubManualRaf();
    const makeFrame = (w: number, h: number) => {
      const data = new ArrayBuffer(12 + w * h * 4);
      new Uint8Array(data).set([76, 81, 48, 49]);
      new DataView(data).setUint32(4, w, true);
      new DataView(data).setUint32(8, h, true);
      return data;
    };
    invoke.mockImplementation((cmd, args) => {
      if (cmd !== "capture_liquid_backdrop") return Promise.resolve();
      const pw = args.width + args.padding * 2, ph = args.height + args.padding * 2;
      return Promise.resolve(makeFrame(pw, ph));
    });
    const { renderer, shell, detail } = fixture();
    detail.offsetParent = shell;
    detail.offsetLeft = 100; detail.offsetTop = 200;
    detail.offsetWidth = 260; detail.offsetHeight = 220;
    detail.rect = { x: 100, y: 200, width: 260, height: 220 };
    renderer.setEnabled(true); raf.tick(performance.now()); await settle();
    const canvas = detail.children[0].children[0];
    expect(canvas.style.width).toBe("404px");
    expect(canvas.style.height).toBe("364px");
    expect(canvas.style.left).toBe("-72px");
    expect(canvas.style.top).toBe("-72px");

    detail.offsetTop = 140;
    detail.offsetHeight = 360;
    detail.rect = { x: 100, y: 140, width: 260, height: 360 };
    renderer.relayout();
    expect(canvas.style.width).toBe("404px");
    expect(canvas.style.height).toBe("364px");
    expect(canvas.style.left).toBe("-72px");
    expect(canvas.style.top).toBe("-12px");

    raf.tick(performance.now() + 20); await settle();
    expect(canvas.style.width).toBe("404px");
    expect(canvas.style.height).toBe("504px");
    expect(canvas.style.left).toBe("-72px");
    expect(canvas.style.top).toBe("-72px");
    renderer.destroy();
  });
});
