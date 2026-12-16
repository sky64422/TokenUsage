import { headline } from "./notch-state";
import { PROVIDER_IDS } from "./types";
import type { ProviderId, ProviderSnapshot, ProviderActivity, NotchLayout, Rect } from "./types";
import { PROVIDER_CATALOG } from "./provider-catalog";
import { clampPct } from "./format";

export function mountNotch(
  root: HTMLElement,
  callbacks: { hover: (id: ProviderId) => void; pin: (id: ProviderId) => void; hoverUpdate?: () => void; clickUpdate?: () => void },
) {
  root.setAttribute("aria-label", "AI usage. Drag to move; right-click for settings.");
  root.innerHTML = `<span class="notch-rest" aria-hidden="true"></span><div class="notch-surface">
    <svg class="notch-shape" aria-hidden="true"><path id="notch-outline"/><defs>
      <clipPath id="notch-finish-clip"><use href="#notch-outline"/></clipPath>
      <linearGradient id="notch-glass-rim" x1="0" y1="0" x2="1" y2="1"><stop stop-color="#eef6ff" stop-opacity=".9"/><stop offset=".18" stop-color="#f9fcff" stop-opacity=".22"/><stop offset=".36" stop-color="#212a33" stop-opacity=".55"/><stop offset=".48" stop-color="#f4f8ff" stop-opacity=".88"/><stop offset=".61" stop-color="#8393a2" stop-opacity=".28"/><stop offset=".79" stop-color="#eff8ff" stop-opacity=".72"/><stop offset="1" stop-color="#d2e3eb" stop-opacity=".5"/></linearGradient>
      <linearGradient id="notch-liquid-rim" x1="0" y1="0" x2="1" y2="1"><stop stop-color="#ffffff" stop-opacity=".9"/><stop offset=".18" stop-color="#74e8ef" stop-opacity=".62"/><stop offset=".26" stop-color="#84b3fa" stop-opacity=".44"/><stop offset=".36" stop-color="#0f2131" stop-opacity=".35"/><stop offset=".52" stop-color="#ffffff" stop-opacity=".12"/><stop offset=".70" stop-color="#eda3d2" stop-opacity=".52"/><stop offset=".78" stop-color="#f5fbff" stop-opacity=".68"/><stop offset="1" stop-color="#ffffff" stop-opacity=".5"/></linearGradient>
    </defs><use class="notch-liquid-volume" href="#notch-outline"/><use class="notch-glass-rim" href="#notch-outline"/><use class="notch-liquid-edge" href="#notch-outline"/></svg>
    <div class="notch-finish" aria-hidden="true"></div><div class="notch-cells"></div>
    <button type="button" class="notch-update-star" hidden aria-label="새 버전 업데이트">
      <svg class="notch-star-svg" viewBox="0 0 24 24" width="22" height="22" aria-hidden="true"><defs><linearGradient id="notch-star-gold-twin" x1="0" y1="0" x2="1" y2="1"><stop stop-color="#fff4c2"/><stop offset=".45" stop-color="#ffd043"/><stop offset="1" stop-color="#fa8c16"/></linearGradient></defs>
        <path d="M 9 4.5 C 9 9.1, 10.9 11, 15.5 11 C 10.9 11, 9 12.9, 9 17.5 C 9 12.9, 7.1 11, 2.5 11 C 7.1 11, 9 9.1, 9 4.5 Z" fill="url(#notch-star-gold-twin)"/><circle cx="9" cy="11" r="1.3" fill="#fff" opacity=".95"/>
        <path d="M 18.5 1 C 18.5 3.5, 19.5 4.5, 22 4.5 C 19.5 4.5, 18.5 5.5, 18.5 8 C 18.5 5.5, 17.5 4.5, 15 4.5 C 17.5 4.5, 18.5 3.5, 18.5 1 Z" fill="url(#notch-star-gold-twin)"/><circle cx="18.5" cy="4.5" r=".8" fill="#fff" opacity=".9"/>
      </svg>
    </button></div>`;
  const cells = root.querySelector<HTMLElement>(".notch-cells")!;
  const updateStar = root.querySelector<HTMLButtonElement>(".notch-update-star")!;
  updateStar.addEventListener("click", e => { e.stopPropagation(); callbacks.clickUpdate?.(); });
  updateStar.addEventListener("pointerenter", () => callbacks.hoverUpdate?.());

  const buttons = new Map<ProviderId, { button: HTMLButtonElement; pct: HTMLElement; fill: SVGElement; status: HTMLElement }>();
  for (const id of PROVIDER_IDS) {
    const button = Object.assign(document.createElement("button"), { className: "notch-cell" });
    button.dataset.id = id;
    button.innerHTML = `<span class="ring-wrap"><svg viewBox="0 0 44 44" aria-hidden="true"><circle class="ring-track" cx="22" cy="22" r="19"/><circle class="ring-fill" cx="22" cy="22" r="19" pathLength="100" visibility="hidden"/></svg><img src="${PROVIDER_CATALOG[id].mark}" alt="" draggable="false"/><span class="activity-orbit" aria-hidden="true"></span><span class="ring-status" hidden>!</span></span><span class="ring-meta"><span class="ring-pct">—</span></span>`;
    button.addEventListener("pointerenter", () => callbacks.hover(id));
    button.addEventListener("click", () => callbacks.pin(id));
    cells.append(button);
    buttons.set(id, {
      button,
      pct: button.querySelector<HTMLElement>(".ring-pct")!,
      fill: button.querySelector<SVGElement>(".ring-fill")!,
      status: button.querySelector<HTMLElement>(".ring-status")!,
    });
  }

  const shapeSvg = root.querySelector("svg")!;
  const shapePath = shapeSvg.querySelector("path")!;
  let lastShapeKey = "", lastRevealed: boolean | null = null;
  let lastSelectedId: ProviderId | null | undefined, lastSelectedPinned: boolean | null = null;

  function shape(l: NotchLayout) {
    const vertical = l.edge === "left" || l.edge === "right";
    const len = (vertical ? l.notch.height : l.notch.width) / l.scale;
    const key = `${l.edge}:${len}:${l.scale}:${l.metrics.content_scale ?? 1}`;
    if (key === lastShapeKey) return;
    lastShapeKey = key;
    const { depth: d, shoulder: s, inner_radius: r, cell, inset, rest_depth, rest_length, content_scale = 1 } = l.metrics;
    for (const [k, v] of [["--notch-depth", `${d}px`], ["--notch-scale", String(content_scale)], ["--notch-cell", `${cell}px`], ["--notch-inset", `${inset}px`], ["--rest-depth", `${rest_depth}px`], ["--rest-length", `${rest_length}px`]]) {
      root.style.setProperty(k, v);
    }
    shapeSvg.setAttribute("viewBox", `0 0 ${vertical ? d : len} ${vertical ? len : d}`);
    shapePath.setAttribute("d", `M${d} 0 A${s} ${s} 0 0 1 ${r} ${s} A${r} ${r} 0 0 0 0 ${s + r} L0 ${len - s - r} A${r} ${r} 0 0 0 ${r} ${len - s} A${s} ${s} 0 0 1 ${d} ${len} Z`);
    shapePath.setAttribute("transform",
      l.edge === "left" ? `translate(${d} 0) scale(-1 1)`
        : l.edge === "bottom" ? "matrix(0 1 1 0 0 0)"
          : l.edge === "top" ? `matrix(0 -1 1 0 0 ${d})` : "");
  }

  return {
    reveal(open: boolean) {
      if (lastRevealed === open) return;
      lastRevealed = open;
      root.classList.toggle("is-folded", !open);
      cells.inert = !open;
      root.setAttribute("aria-expanded", String(open));
    },
    activity(states: ProviderActivity[]) {
      for (const [id, { button }] of buttons) {
        const state = states.find(s => s.provider_id === id)?.state ?? "unknown";
        if (button.dataset.activity !== state) {
          button.dataset.activity = state;
          if (state === "running") button.setAttribute("aria-description", `${id}: working`);
          else button.removeAttribute("aria-description");
        }
        button.removeAttribute("title");
      }
    },
    update(snaps: ProviderSnapshot[], enabled: ProviderId[]) {
      for (const [id, { button: b, pct, fill, status }] of buttons) {
        const hidden = !enabled.includes(id);
        if (b.hidden !== hidden) b.hidden = hidden;
        const s = snaps.find(v => v.provider_id === id);
        if (!s) {
          if (b.className !== "notch-cell level-na") b.className = "notch-cell level-na";
          if (pct.textContent !== "—") pct.textContent = "—";
          if (fill.style.strokeDasharray !== "0 100") fill.style.strokeDasharray = "0 100";
          if (fill.getAttribute("visibility") !== "hidden") fill.setAttribute("visibility", "hidden");
          if (!status.hidden) status.hidden = true;
          if (status.title !== "") status.title = "";
          const label = `${id}: waiting for usage`;
          if (b.getAttribute("aria-label") !== label) b.setAttribute("aria-label", label);
          continue;
        }
        const h = headline(s);
        const cls = `notch-cell ${h.level}`;
        if (b.className !== cls) b.className = cls;
        if (pct.textContent !== h.text) pct.textContent = h.text;
        const used = clampPct(h.fill) ?? 0;
        const dash = `${used} 100`;
        if (fill.style.strokeDasharray !== dash) fill.style.strokeDasharray = dash;
        const vis = used > 0 ? "visible" : "hidden";
        if (fill.getAttribute("visibility") !== vis) fill.setAttribute("visibility", vis);
        if (status.hidden !== !h.degraded) status.hidden = !h.degraded;
        const title = h.degraded ? (s.message || s.status.replaceAll("_", " ")) : "";
        if (status.title !== title) status.title = title;
        const label = `${s.display_name}: ${h.label}, ${h.text} used${h.degraded ? `, ${s.status.replaceAll("_", " ")}` : ""}${h.secondaryRisk ? `, other limits: ${h.secondaryRisk}` : ""}. Click to keep open.`;
        if (b.getAttribute("aria-label") !== label) b.setAttribute("aria-label", label);
      }
    },
    layout(l: NotchLayout) {
      if (root.dataset.edge !== l.edge) root.dataset.edge = l.edge;
      positionNotch(root, l.notch, l);
      shape(l);
    },
    select(id: ProviderId | null, pinned: boolean) {
      if (lastSelectedId === id && lastSelectedPinned === pinned) return;
      lastSelectedId = id;
      lastSelectedPinned = pinned;
      for (const [key, { button: b }] of buttons) {
        b.dataset.detailOpen = String(key === id);
        b.setAttribute("aria-pressed", String(pinned && key === id));
      }
    },
    setUpdateReady(ready: boolean, version?: string) {
      if (updateStar.hidden !== !ready) updateStar.hidden = !ready;
      if (ready && version) {
        updateStar.setAttribute("aria-label", `v${version} 업데이트`);
        updateStar.removeAttribute("title");
      }
    },
  };
}

const setStyle = (el: HTMLElement, prop: "left" | "right" | "top" | "bottom" | "width" | "height", v: string) => {
  if (el.style[prop] !== v) el.style[prop] = v;
};

export function positionNotch(el: HTMLElement, r: Rect, l: NotchLayout) {
  setStyle(el, "width", `${r.width / l.scale}px`);
  setStyle(el, "height", `${r.height / l.scale}px`);
  if (l.anchor_x === "right") {
    setStyle(el, "right", `${((l.window.x + l.window.width) - (r.x + r.width)) / l.scale}px`);
    setStyle(el, "left", "");
  } else {
    setStyle(el, "left", `${(r.x - l.window.x) / l.scale}px`);
    setStyle(el, "right", "");
  }
  if (l.anchor_y === "bottom") {
    setStyle(el, "bottom", `${((l.window.y + l.window.height) - (r.y + r.height)) / l.scale}px`);
    setStyle(el, "top", "");
  } else {
    setStyle(el, "top", `${(r.y - l.window.y) / l.scale}px`);
    setStyle(el, "bottom", "");
  }
}

export function position(el: HTMLElement, r: Rect, l: NotchLayout) {
  setStyle(el, "left", `${(r.x - l.window.x) / l.scale}px`);
  setStyle(el, "top", `${(r.y - l.window.y) / l.scale}px`);
  setStyle(el, "width", `${r.width / l.scale}px`);
  setStyle(el, "height", `${r.height / l.scale}px`);
}
