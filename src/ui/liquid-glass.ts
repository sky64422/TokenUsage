import { invoke } from "@tauri-apps/api/core";
import { createLiquidLoop } from "./liquid-loop.ts";
import { decodeLiquidFrame, liquidWash } from "./liquid-frame.ts";
import { liquidContrast } from "./liquid-contrast.ts";
import { logCaptureEvent } from "./capture-log.ts";

const NS = "http://www.w3.org/2000/svg";
const MATERIALS = {
  glass: { bezel: 20, displacement: 18, dispersion: [.985, 1, 1.015], blur: [4, 10], saturation: 1.04, brightness: 1.02 },
  liquid: { bezel: 28, displacement: 0, dispersion: [.93, 1, 1.07], blur: [2.5, 8], saturation: 1.08, brightness: 1.03 },
};

const IDLE_FRAME_MS = 1000 / 60;
const DRAG_FRAME_MS = 1000 / 60;
const REDUCED_FRAME_MS = 250;
const SETTLING_FRAME_MS = 100;
const SETTLING_AFTER_MS = 150;
const STATIC_AFTER_MS = 400;
const STATIC_HEARTBEAT_MS = 1000;
const LIQUID_BLUR_PX = [14, 24] as const;
const BLUR_EDGE_PADDING_FACTOR = 3;

interface SurfaceLayer {
  surface: HTMLElement;
  layer: HTMLDivElement;
  canvas: HTMLCanvasElement;
  ctx: CanvasRenderingContext2D | null;
  filter: SVGFilterElement;
  key: string;
  mappedKey: string;
  slot: number;
  generation: number;
  effect: string;
  scratch: HTMLCanvasElement | null;
  scratchCtx: CanvasRenderingContext2D | null;
  padding: number;
  lastWash: string;
  lastPos: string;
}

interface CapturedFrame {
  entry: SurfaceLayer;
  pixels: Uint8ClampedArray;
  width: number;
  height: number;
  logicalWidth: number;
  logicalHeight: number;
  key: string;
  generation: number;
}

export function mountLiquidGlass(shell: HTMLElement, rail: HTMLElement, detail: HTMLElement) {
  let material = MATERIALS.glass;
  let materialTheme: "glass" | "liquid" | null = null;
  const defs = document.createElementNS(NS, "svg");
  defs.setAttribute("class", "liquid-filter-defs");
  defs.setAttribute("aria-hidden", "true");
  const defsHost = document.createElementNS(NS, "defs");
  defs.append(defsHost);
  shell.append(defs);

  const motion = matchMedia("(prefers-reduced-motion: reduce)");
  const entries: SurfaceLayer[] = [rail, detail].map((surface, index) => {
    const layer = document.createElement("div");
    layer.className = "liquid-layer";
    layer.setAttribute("aria-hidden", "true");
    layer.hidden = true;
    const canvas = document.createElement("canvas");
    layer.append(canvas);

    if (index === 0) surface.querySelector(".notch-finish")!.before(layer);
    else surface.prepend(layer);

    const filter = document.createElementNS(NS, "filter");
    filter.id = `liquid-lens-${index}`;
    filter.setAttribute("color-interpolation-filters", "sRGB");
    filter.setAttribute("x", "0");
    filter.setAttribute("y", "0");
    filter.setAttribute("width", "100%");
    filter.setAttribute("height", "100%");
    filter.innerHTML = `<feImage result="map" preserveAspectRatio="none"/>
      <feDisplacementMap in="SourceGraphic" in2="map" scale="${material.displacement * material.dispersion[0]}" xChannelSelector="R" yChannelSelector="G" result="r"/>
      <feColorMatrix in="r" type="matrix" values="1 0 0 0 0  0 0 0 0 0  0 0 0 0 0  0 0 0 1 0" result="red"/>
      <feDisplacementMap in="SourceGraphic" in2="map" scale="${material.displacement}" xChannelSelector="R" yChannelSelector="G" result="g"/>
      <feColorMatrix in="g" type="matrix" values="0 0 0 0 0  0 1 0 0 0  0 0 0 0 0  0 0 0 1 0" result="green"/>
      <feDisplacementMap in="SourceGraphic" in2="map" scale="${material.displacement * material.dispersion[2]}" xChannelSelector="R" yChannelSelector="G" result="b"/>
      <feColorMatrix in="b" type="matrix" values="0 0 0 0 0  0 0 0 0 0  0 0 1 0 0  0 0 0 1 0" result="blue"/>
      <feBlend in="red" in2="green" mode="screen" result="rg"/><feBlend in="rg" in2="blue" mode="screen"/>`;
    defsHost.append(filter);

    const effect = "";
    canvas.style.filter = effect;
    return {
      surface, layer, canvas, ctx: null, filter, key: "", mappedKey: "", slot: index, generation: 0,
      effect, scratch: null, scratchCtx: null, padding: 0, lastWash: "", lastPos: "",
    };
  });

  let enabled = false, destroyed = false, nativeVisible = true;
  let lastChangedAt = performance.now(), lastVisible = false;
  let lastDetailHidden = detail.hidden, lastDragging = false;
  let lastEventRefresh = -Infinity;
  let lastCaptureAt = -Infinity;
  let eventTimer: ReturnType<typeof setTimeout> | undefined;
  let blurTimer: ReturnType<typeof setTimeout> | undefined;

  const clear = (releaseBuffers = false) => entries.forEach(entry => {
    entry.layer.hidden = true;
    entry.generation++;
    entry.lastWash = "";
    delete entry.surface.dataset.contrast;
    if (!releaseBuffers) return;
    entry.key = "";
    entry.mappedKey = "";
    entry.lastPos = "";
    entry.canvas.width = entry.canvas.height = 0;
    entry.canvas.style.filter = "";
    entry.filter.querySelector("feImage")?.removeAttribute("href");
    if (entry.scratch) {
      entry.scratch.width = entry.scratch.height = 0;
      entry.scratch = null;
      entry.scratchCtx = null;
    }
  });

  const loop = createLiquidLoop<CapturedFrame[]>({
    request: cb => requestAnimationFrame(cb),
    cancel: id => cancelAnimationFrame(id),
    interval: now => {
      if (motion.matches) return REDUCED_FRAME_MS;
      if (rail.classList.contains("is-dragging")) return DRAG_FRAME_MS;
      const unchangedFor = now - lastChangedAt;
      return unchangedFor >= STATIC_AFTER_MS
        ? STATIC_HEARTBEAT_MS
        : unchangedFor >= SETTLING_AFTER_MS
          ? SETTLING_FRAME_MS
          : IDLE_FRAME_MS;
    },
    capture,
    paint: (frames, now) => {
      let painted = false;
      frames.forEach(({ entry, pixels, width, height, logicalWidth, logicalHeight, key, generation }) => {
        if (entry.key !== key || entry.generation !== generation || entry.surface.hidden) return;
        if (entry.mappedKey !== key) {
          mapFor(entry, logicalWidth, logicalHeight);
          entry.mappedKey = key;
        }
        const ctx = entry.ctx ?? (entry.ctx = entry.canvas.getContext("2d", { alpha: false }));
        if (!ctx) return;
        const image = new ImageData(pixels, width, height);

        if (materialTheme === "glass") {
          const wash = liquidWash(pixels).toFixed(3);
          if (wash !== entry.lastWash) {
            entry.lastWash = wash;
            entry.layer.style.setProperty("--liquid-wash", wash);
          }
        } else if (materialTheme === "liquid") {
          const prevContrast = entry.surface.dataset.contrast;
          const nextContrast = liquidContrast(pixels, prevContrast);
          if (nextContrast !== prevContrast) {
            entry.surface.dataset.contrast = nextContrast;
          }
        }

        if (width === entry.canvas.width && height === entry.canvas.height) {
          ctx.putImageData(image, 0, 0);
        } else {
          const scratch = entry.scratch ?? (entry.scratch = document.createElement("canvas"));
          if (scratch.width !== width || scratch.height !== height) {
            scratch.width = width;
            scratch.height = height;
          }
          const sctx = entry.scratchCtx ?? (entry.scratchCtx = scratch.getContext("2d", { alpha: false }));
          sctx!.putImageData(image, 0, 0);
          // The native image includes real desktop pixels around the blur footprint.
          ctx.drawImage(scratch, 0, 0, width, height, 0, 0, entry.canvas.width, entry.canvas.height);
        }
        if (entry.layer.hidden) entry.layer.hidden = false;
        painted = true;
      });

      if (painted) {
        if (shell.dataset.liquidStatus !== "ready") shell.dataset.liquidStatus = "ready";
        lastChangedAt = now;
      }
    },
    dispose: frames => {
      frames.length = 0;
    },
    release: async () => {
      await invoke("destroy_liquid_backdrop");
    },
    fail: error => {
      clear(true);
      shell.dataset.liquidStatus = "unavailable";
      console.error("Liquid backdrop:", error);
    },
  });

  function sync() {
    const visible = nativeVisible && enabled && !document.hidden && (!rail.classList.contains("is-folded") || !detail.hidden);
    const dragging = rail.classList.contains("is-dragging");
    // Drop completions from the previous drag state without replacing the glass
    // effect or tearing down the monitor capture session.
    if (dragging !== lastDragging) entries.forEach(entry => entry.generation++);
    if (visible && (!lastVisible || detail.hidden !== lastDetailHidden || dragging !== lastDragging)) {
      lastChangedAt = performance.now();
      loop.refresh();
    }
    lastVisible = visible;
    lastDetailHidden = detail.hidden;
    lastDragging = dragging;
    if (!visible) clear(!enabled || !nativeVisible || document.hidden);
    if (!visible) { clearTimeout(eventTimer); eventTimer = undefined; }
    loop.setEnabled(visible);
  }

  const events = new AbortController();
  document.addEventListener("visibilitychange", sync, { signal: events.signal });
  const observer = new MutationObserver(records => {
    for (const record of records) {
      if (record.target === detail && record.attributeName === "hidden") entries[1].generation++;
    }
    sync();
  });
  observer.observe(rail, { attributes: true, attributeFilter: ["class"] });
  observer.observe(detail, { attributes: true, attributeFilter: ["hidden"] });
  window.addEventListener("pointerdown", () => {
    logCaptureEvent("POINTER", "liquid window pointerdown");
    loop.refresh();
  }, { signal: events.signal });
  rail.addEventListener("pointerenter", () => {
    logCaptureEvent("POINTER", "liquid rail pointerenter");
    loop.refresh();
  }, { signal: events.signal });
  window.addEventListener("blur", () => {
    logCaptureEvent("FOCUS", "liquid window blur");
    lastChangedAt = 0;
    void invoke("release_liquid_backdrop");
    clearTimeout(blurTimer);
    blurTimer = setTimeout(() => {
      blurTimer = undefined;
      if (!destroyed && enabled && nativeVisible && !document.hidden) {
        lastChangedAt = performance.now();
        loop.refresh();
      }
    }, 800);
  }, { signal: events.signal });
  window.addEventListener("focus", () => {
    logCaptureEvent("FOCUS", "liquid window focus");
    lastChangedAt = performance.now();
    loop.refresh();
  }, { signal: events.signal });

  function mapFor(entry: SurfaceLayer, width: number, height: number) {
    entry.canvas.style.filter = entry.effect;
    const pad = materialTheme === "liquid" ? LIQUID_BLUR_PX[entry.slot] * BLUR_EDGE_PADDING_FACTOR : 0;
    entry.padding = pad;
    entry.canvas.width = width + pad * 2;
    entry.canvas.height = height + pad * 2;
    entry.canvas.style.position = pad ? "absolute" : "";
    entry.canvas.style.left = entry.canvas.style.top = pad ? `-${pad}px` : "";
    entry.canvas.style.width = pad ? `calc(100% + ${pad * 2}px)` : "";
    entry.canvas.style.height = pad ? `calc(100% + ${pad * 2}px)` : "";

    if (material.displacement === 0) return;
    const contentScale = Number(getComputedStyle(entry.surface).getPropertyValue("--notch-scale")) || 1;
    const bezel = material.bezel * contentScale;
    entry.filter.querySelectorAll("feDisplacementMap").forEach((node, index) => {
      const dispersion = material.dispersion[index];
      node.setAttribute("scale", String(material.displacement * contentScale * dispersion));
    });
    const mask = document.createElement("canvas");
    mask.width = width;
    mask.height = height;
    const ctx = mask.getContext("2d", { willReadFrequently: true })!;
    ctx.fillStyle = "#fff";
    if (entry.surface === rail) {
      const path = rail.querySelector<SVGPathElement>("#notch-outline")!;
      const m = path.transform.baseVal.consolidate()?.matrix;
      if (m) ctx.setTransform(m.a, m.b, m.c, m.d, m.e, m.f);
      ctx.fill(new Path2D(path.getAttribute("d")!));
      ctx.resetTransform();
    } else {
      ctx.beginPath();
      ctx.roundRect(0, 0, width, height, 16 * contentScale);
      ctx.fill();
    }
    const pixels = ctx.getImageData(0, 0, width, height).data;
    const dist = new Float32Array(width * height);
    for (let y = 0; y < height; y++) {
      for (let x = 0; x < width; x++) {
        const i = y * width + x;
        dist[i] = pixels[i * 4 + 3] < 128 ? 0 : Math.min(x + 1, y + 1, width - x, height - y, bezel + 2);
      }
    }
    for (let y = 1; y < height; y++) {
      for (let x = 1; x < width; x++) {
        const i = y * width + x;
        dist[i] = Math.min(dist[i], dist[i - 1] + 1, dist[i - width] + 1, dist[i - width - 1] + Math.SQRT2);
      }
    }
    for (let y = height - 2; y >= 0; y--) {
      for (let x = width - 2; x >= 0; x--) {
        const i = y * width + x;
        dist[i] = Math.min(dist[i], dist[i + 1] + 1, dist[i + width] + 1, dist[i + width + 1] + Math.SQRT2);
      }
    }
    const map = ctx.createImageData(width, height);
    for (let y = 0; y < height; y++) {
      for (let x = 0; x < width; x++) {
        const i = y * width + x, d = dist[i];
        const gx = (dist[y * width + Math.min(width - 1, x + 1)] - dist[y * width + Math.max(0, x - 1)]) / 2;
        const gy = (dist[Math.min(height - 1, y + 1) * width + x] - dist[Math.max(0, y - 1) * width + x]) / 2;
        const length = Math.hypot(gx, gy) || 1;
        const bend = d > 0 && d < bezel ? (1 - d / bezel) ** 2 : 0;
        map.data[i * 4] = 128 + gx / length * bend * 116;
        map.data[i * 4 + 1] = 128 + gy / length * bend * 116;
        map.data[i * 4 + 2] = 128;
        map.data[i * 4 + 3] = 255;
      }
    }
    ctx.putImageData(map, 0, 0);
    entry.filter.querySelector("feImage")!.setAttribute("href", mask.toDataURL());
  }

  function surfaceKey(width: number, height: number, ratio: number) {
    return `${width}:${height}:${rail.dataset.edge}:${ratio}:${shell.style.getPropertyValue("--notch-scale")}`;
  }

  async function capture(): Promise<CapturedFrame[]> {
    lastCaptureAt = performance.now();
    const frames: CapturedFrame[] = [];
    const activeSurfaces = (!rail.hidden && !rail.classList.contains("is-folded") ? 1 : 0)
      | (!detail.hidden && !rail.classList.contains("is-dragging") ? 2 : 0);
    try {
      for (const entry of entries) {
        if (!(activeSurfaces & (1 << entry.slot))) continue;
        const rect = entry.surface.getBoundingClientRect();
        const width = Math.round(entry.surface.offsetWidth || rect.width);
        const height = Math.round(entry.surface.offsetHeight || rect.height);
        if (!width || !height) continue;
        const ratio = devicePixelRatio || 1;
        const key = surfaceKey(width, height, ratio);
        if (key !== entry.key) {
          entry.key = key;
          entry.generation++;
        }
        const generation = entry.generation;
        const x = Math.max(0, Math.round(rect.x * ratio));
        const y = Math.max(0, Math.round(rect.y * ratio));
        entry.lastPos = `${Math.round(rect.x)}:${Math.round(rect.y)}`;
        const w = Math.min(Math.round(width * ratio), Math.round(innerWidth * ratio) - x);
        const h = Math.min(Math.round(height * ratio), Math.round(innerHeight * ratio) - y);
        if (w <= 0 || h <= 0) continue;

        const dragging = rail.classList.contains("is-dragging");
        const padding = materialTheme === "liquid"
          ? Math.ceil(LIQUID_BLUR_PX[entry.slot] * BLUR_EDGE_PADDING_FACTOR * ratio) : 0;
        const cachePadding = materialTheme === "liquid"
          ? Math.ceil(Math.max(...LIQUID_BLUR_PX) * BLUR_EDGE_PADDING_FACTOR * ratio) : 0;
        const data = await invoke<ArrayBuffer>("capture_liquid_backdrop", {
          x, y, width: w, height: h, surface: entry.slot, generation, dragging, padding, cachePadding, activeSurfaces,
        });
        if (!data.byteLength) continue;
        if (entry.key !== key || entry.generation !== generation) continue;
        const pixels = decodeLiquidFrame(data, w + padding * 2, h + padding * 2);
        frames.push({ entry, pixels, width: w + padding * 2, height: h + padding * 2, logicalWidth: width, logicalHeight: height, key, generation });
      }
      return frames;
    } catch (error) {
      frames.length = 0;
      throw error;
    } finally {
      // Continuous video must not keep the rolling native exclusion lease alive.
      await invoke("release_liquid_backdrop");
    }
  }

  return {
    refresh() {
      // Window events are hints: only changed pixels prolong the fast cadence.
      if (!enabled || !nativeVisible || document.hidden || destroyed) return;
      if (eventTimer !== undefined) return;
      const wake = () => {
        const now = performance.now();
        const delay = Math.max(lastEventRefresh, lastCaptureAt)
          + (motion.matches ? REDUCED_FRAME_MS : IDLE_FRAME_MS) - now;
        // A normal capture may have run while this hint was waiting. Recheck
        // its deadline so the hint cannot bypass the active frame-rate ceiling.
        if (delay > 0) { eventTimer = setTimeout(wake, Math.ceil(delay)); return; }
        eventTimer = undefined;
        lastEventRefresh = now;
        loop.refresh();
      };
      wake();
    },
    relayout() {
      // Ignore position-only events, but invalidate an in-flight image as soon
      // as edge, size or DPI changes, before that image can paint the new shape.
      const ratio = devicePixelRatio || 1;
      if (rail.classList.contains("is-dragging")) {
        for (const entry of entries) {
          const rect = entry.surface.getBoundingClientRect();
          const key = surfaceKey(Math.round(entry.surface.offsetWidth || rect.width),
            Math.round(entry.surface.offsetHeight || rect.height), ratio);
          if (key !== entry.key) { entry.key = key; entry.generation++; }
        }
        return;
      }
      for (const entry of entries) {
        if (entry.surface.hidden) {
          if (entry.key) { entry.key = ""; entry.lastPos = ""; entry.generation++; }
          continue;
        }
        const rect = entry.surface.getBoundingClientRect();
        const key = surfaceKey(Math.round(entry.surface.offsetWidth || rect.width),
          Math.round(entry.surface.offsetHeight || rect.height), ratio);
        const pos = `${Math.round(rect.x)}:${Math.round(rect.y)}`;
        if (key !== entry.key || pos !== entry.lastPos) {
          entry.key = "";
          entry.lastPos = pos;
          entry.generation++;
        }
      }
      lastChangedAt = performance.now();
      loop.refresh();
    },
    setVisible(value: boolean) {
      nativeVisible = value;
      sync();
    },
    setEnabled(value: boolean) {
      const nextTheme = shell.dataset.theme === "liquid" ? "liquid" : "glass";
      if (destroyed || (enabled === value && materialTheme === nextTheme)) return;
      if (materialTheme !== nextTheme) {
        loop.setEnabled(false);
        clear(true);
        materialTheme = nextTheme;
        material = MATERIALS[nextTheme];
        for (const entry of entries) {
          const blur = nextTheme === "liquid"
            ? `calc(var(--liquid-opacity, .88) * ${LIQUID_BLUR_PX[entry.slot]}px)`
            : `${material.blur[entry.slot]}px`;
          entry.effect = `${material.displacement === 0 ? "" : `url(#${entry.filter.id}) `}blur(${blur}) saturate(${material.saturation}) brightness(${material.brightness})`;
        }
      }
      enabled = value;
      delete shell.dataset.liquidStatus;
      sync();
    },
    destroy() {
      destroyed = true;
      clearTimeout(eventTimer);
      clearTimeout(blurTimer);
      loop.destroy();
      observer.disconnect();
      events.abort();
      clear(true);
      entries.forEach(entry => entry.layer.remove());
      defs.remove();
      void invoke("destroy_liquid_backdrop");
    },
  };
}
