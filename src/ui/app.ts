import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { applyPanelOpacity } from "./opacity";
import { mountProviders } from "./providers";
import { mountSettingsPanel } from "./settings-panel";
import { mountNotch, position } from "./notch";
import { createNotchSurface } from "./notch-surface";
import { mountNotchDrag, type DragNotice } from "./notch-drag";
import { mountLiquidGlass } from "./liquid-glass";
import { mountUpdateCard } from "./update-card";
import { logCaptureEvent } from "./capture-log";
import { createCloseDelay, initialNotchState, reduceNotchState, type NotchEvent } from "./notch-state";
import {
  PROVIDER_IDS, type AppSettings, type DiagnosticsSnapshot, type NotchLayout,
  type PersistedState, type ProviderActivity, type ProviderSnapshot, type UpdateInfo,
} from "./types";

const SURFACE_PADDING = 36;

export async function mountApp(root: HTMLElement): Promise<void> {
  root.innerHTML = `<div class="notch-shell"><nav class="notch" aria-label="AI usage"></nav><section class="notch-detail" aria-label="Usage detail" hidden><div class="detail-body"><div class="detail-quota"><div class="quota-root"></div></div><div class="detail-settings" hidden><div class="settings-root"></div></div><div class="detail-update" hidden><div class="update-root"></div></div><p class="notch-error" role="status" hidden></p></div></section></div>`;
  const q = <T extends HTMLElement>(s: string) => root.querySelector<T>(s)!;
  const shell = q(".notch-shell"), rail = q(".notch"), detail = q(".notch-detail");
  const body = q(".detail-body"), quota = q(".detail-quota"), settingsArea = q(".detail-settings");
  const updateArea = q(".detail-update"), errorEl = q(".notch-error");

  let persisted = await invoke<PersistedState>("get_state");
  let snaps: ProviderSnapshot[] = [], latestActivities: ProviderActivity[] = [];
  let interaction = initialNotchState(), beforeDrag = initialNotchState();
  let layout: NotchLayout | undefined, lastQuota = "", readyToCapture = false;
  let latestUpdateInfo: UpdateInfo | null = null, dismissedVersion: string | null = null;
  const win = getCurrentWindow();
  const enabled = () => PROVIDER_IDS.filter(id => persisted.settings[id].enabled);
  const fail = (e: unknown) => { console.error(e); errorEl.textContent = String(e); errorEl.hidden = false; };
  const events = new AbortController(), eventOptions = { signal: events.signal };
  const unlisteners: Array<() => void> = [];

  const surface = createNotchSurface({
    send: req => invoke<NotchLayout>("set_notch_surface", { ...req }),
    paint: paintLayout,
    fail,
  });
  const drag = mountNotchDrag(rail, () => layout, {
    begin: id => invoke<void>("begin_notch_drag", { id }),
    finish: (id, cancel) => invoke<void>("finish_notch_drag", { id, cancel }),
    onStart: () => { beforeDrag = { ...interaction }; closeDelay.cancel(); },
    onNotice: event => {
      if (event.active) closeDelay.cancel();
      if (event.finished) {
        if (event.active) interaction = beforeDrag.settings || beforeDrag.pinned ? beforeDrag : initialNotchState();
        if (event.error) { fail(event.error); interaction = reduceNotchState(interaction, { type: "settings" }); }
      }
      render();
    },
    fail,
  });
  const closeDelay = createCloseDelay(() => { if (drag.sessionId === null) dispatch({ type: "leave" }); });

  const updateCard = mountUpdateCard(q(".update-root"), {
    onConfirm: () => dispatch({ type: "reset" }),
    onDismiss: () => { dismissedVersion = latestUpdateInfo?.version ?? null; notch.setUpdateReady(false); dispatch({ type: "reset" }); },
  });
  const notch = mountNotch(rail, {
    hover: id => { if (!drag.dragging && persisted.settings.hover_detail) { closeDelay.cancel(); dispatch({ type: "hover", id }); } },
    pin: id => dispatch(interaction.provider === id && interaction.pinned ? { type: "reset" } : { type: "pin", id }),
    hoverUpdate: () => { if (!drag.dragging && persisted.settings.hover_detail) { closeDelay.cancel(); dispatch({ type: "update" }); } },
    clickUpdate: () => { closeDelay.cancel(); dispatch(interaction.update ? { type: "reset" } : { type: "update" }); },
  });
  const providers = mountProviders(q(".quota-root"), () => { if (interaction.provider && !interaction.settings) requestSurface(); });
  const liquidGlass = mountLiquidGlass(shell, rail, detail);

  function onUpdateReady(info: UpdateInfo) {
    latestUpdateInfo = info;
    if (dismissedVersion === info.version) return;
    dismissedVersion = null;
    updateCard.setUpdate(info);
    notch.setUpdateReady(true, info.version);
  }
  function applyAppearanceClasses(st: AppSettings) {
    shell.dataset.theme = st.theme ?? "liquid";
    if (readyToCapture) liquidGlass.setEnabled(st.theme === "glass" || st.theme === "liquid");
    const showAnim = st.show_orbit !== false || st.show_icon_glow !== false;
    rail.classList.toggle("hide-orbit", !showAnim);
    rail.classList.toggle("hide-icon-glow", !showAnim);
  }
  applyAppearanceClasses(persisted.settings);
  applyPanelOpacity(shell, persisted.settings.opacity);

  let opacityChain: Promise<void> = Promise.resolve();
  const settings = mountSettingsPanel(q(".settings-root"), persisted.settings, {
    onTheme: async theme => { await invoke("set_theme", { theme }); persisted.settings.theme = theme; applyAppearanceClasses(persisted.settings); },
    onAutostart: async v => { await invoke("set_autostart", { enabled: v }); persisted.settings.autostart = v; },
    onHoverDetail: async v => { await invoke("set_hover_detail", { enabled: v }); persisted.settings.hover_detail = v; },
    onAlwaysShowNotch: async v => { await invoke("set_always_show_notch", { enabled: v }); persisted.settings.always_show_notch = v; },
    onShowAnimation: async v => {
      await invoke("set_show_animation", { enabled: v });
      persisted.settings.show_orbit = persisted.settings.show_icon_glow = v;
      applyAppearanceClasses(persisted.settings);
    },
    onOpacityChange: opacity => {
      applyPanelOpacity(shell, opacity);
      if (Math.abs(persisted.settings.opacity - opacity) < 1e-6) return;
      persisted.settings.opacity = opacity;
      opacityChain = opacityChain
        .then(() => invoke("set_opacity", { opacity }))
        .then(() => undefined, err => console.error("Opacity save failed", err));
    },
    onProviderEnabled: async (provider, isEnabled) => {
      const prevEnabled = persisted.settings[provider].enabled;
      try {
        persisted.settings[provider].enabled = isEnabled;
        snaps = await invoke("set_provider_enabled", { provider, enabled: isEnabled });
        persisted = await invoke("get_state");
        refreshView();
      } catch (e) {
        persisted.settings[provider].enabled = prevEnabled;
        persisted = await invoke<PersistedState>("get_state").catch(() => persisted);
        refreshView();
        throw e;
      }
    },
    onClose: () => dispatch({ type: "reset" }),
    onDiagnostics: async () => {
      const diag = await invoke<DiagnosticsSnapshot>("get_diagnostics");
      await navigator.clipboard.writeText(diag.lines.join("\n"));
    },
    onQuit: () => { void invoke("quit_app").catch(fail); },
    onTabChange: () => { if (interaction.settings) requestSurface(); },
  }, await getVersion());
  settings.show();

  let lastLayoutKey = "", lastDetailRadius = "", lastScaleVar = "";
  let lastContentScale = -1, lastMonitorScale = -1;
  let lastExpandedProvider: string | null = null, lastExpandedTarget: number | null = null;
  function paintLayout(next: NotchLayout) {
    const d = next.detail;
    const key = `${next.edge}:${next.scale}:${next.notch.x},${next.notch.y},${next.notch.width},${next.notch.height}:${next.window.x},${next.window.y},${next.window.width},${next.window.height}:${d ? `${d.x},${d.y},${d.width},${d.height}` : "none"}`;
    if (key === lastLayoutKey) {
      if (d) {
        const expectedHeight = `${d.height / next.scale}px`;
        if (detail.style.height !== expectedHeight) position(detail, d, next);
      }
      return;
    }
    lastLayoutKey = key;
    layout = next;
    notch.layout(next);
    if (shell.dataset.edge !== next.edge) shell.dataset.edge = next.edge;
    const radiusVal = `${next.metrics.detail_radius}px`;
    if (radiusVal !== lastDetailRadius) shell.style.setProperty("--detail-radius", lastDetailRadius = radiusVal);
    const currentScale = next.metrics.content_scale ?? 1;
    const scaleVal = String(currentScale);
    if (scaleVal !== lastScaleVar) shell.style.setProperty("--notch-scale", lastScaleVar = scaleVal);
    if (d) position(detail, d, next);
    if (readyToCapture) liquidGlass.relayout();
    const scaleChanged = (lastContentScale !== -1 && Math.abs(lastContentScale - currentScale) > 0.001)
      || (lastMonitorScale !== -1 && Math.abs(lastMonitorScale - next.scale) > 0.001);
    lastContentScale = currentScale; lastMonitorScale = next.scale;
    if (scaleChanged && !drag.dragging && (interaction.settings || interaction.provider !== null)) requestSurface();
  }

  function requestSurface() {
    const expanded = !drag.dragging && (interaction.settings || interaction.update || interaction.provider !== null);
    const scale = layout?.metrics.content_scale ?? 1;
    const height = !expanded ? 0
      : interaction.settings ? settings.getContentHeight(scale)
        : Math.ceil(Math.max(body.offsetHeight, body.scrollHeight) + SURFACE_PADDING * scale);
    let target: number | null = null;
    if (interaction.update) {
      target = (layout?.metrics.inset ?? 44) / 2;
    } else if (interaction.provider && !interaction.settings) {
      const cell = root.querySelector<HTMLElement>(`.notch-cell[data-id="${interaction.provider}"]`);
      if (cell && cell.offsetHeight > 0) {
        const vertical = !layout || layout.edge === "left" || layout.edge === "right";
        target = vertical ? cell.offsetTop + cell.offsetHeight / 2 : cell.offsetLeft + cell.offsetWidth / 2;
      } else {
        const index = enabled().indexOf(interaction.provider);
        if (index >= 0) target = (layout?.metrics.inset ?? 6) + index * (layout?.metrics.cell ?? 70) + (layout?.metrics.cell ?? 70) / 2;
      }
    }
    if (expanded && !interaction.settings && !interaction.update && interaction.provider !== null
      && interaction.provider === lastExpandedProvider && target === lastExpandedTarget
      && !detail.hidden && layout?.detail && layout.edge !== "bottom") {
      const currentTop = (layout.detail.y - layout.window.y) / layout.scale;
      if (height >= Math.ceil(48 * scale) && currentTop + height <= layout.window.height / layout.scale) {
        const nextHeight = `${height}px`;
        if (detail.style.height !== nextHeight) { detail.style.height = nextHeight; if (readyToCapture) liquidGlass.relayout(); }
      }
    }
    lastExpandedProvider = expanded && !interaction.settings && !interaction.update ? interaction.provider : null;
    lastExpandedTarget = target;
    surface.request({ expanded, height, target, providers: enabled() });
  }

  function syncActiveProviderCard(): boolean {
    if (!interaction.provider || interaction.settings || interaction.update) return false;
    const snap = snaps.find(s => s.provider_id === interaction.provider);
    const act = latestActivities.find(a => a.provider_id === interaction.provider)?.state;
    const key = snap
      ? `${JSON.stringify([(({ as_of: _a, token_usage: _t, ...rest }) => rest)(snap), snap.token_usage ? { day: snap.token_usage.as_of.slice(0, 10), ...(({ as_of: _t, ...tu }) => tu)(snap.token_usage) } : null])}:${act}`
      : `none:${act}`;
    if (key === lastQuota) return false;
    providers.setSnapshots(snap ? [snap] : []);
    lastQuota = key;
    return true;
  }

  function render() {
    notch.select(interaction.settings || drag.dragging || interaction.update ? null : interaction.provider, interaction.pinned);
    detail.hidden = drag.dragging || (!interaction.settings && !interaction.provider && !interaction.update);
    settingsArea.hidden = !interaction.settings;
    if (interaction.settings) settings.show(); else settings.hide();
    detail.classList.toggle("is-settings", interaction.settings);
    quota.hidden = interaction.settings || Boolean(interaction.update);
    updateArea.hidden = !interaction.update;
    syncActiveProviderCard();
    requestSurface();
  }
  const dispatch = (event: NotchEvent) => { interaction = reduceNotchState(interaction, event); render(); };
  function refreshView() {
    applyAppearanceClasses(persisted.settings);
    const ids = enabled();
    interaction = reduceNotchState(interaction, { type: "providers", ids });
    notch.update(snaps, ids);
    if (layout) notch.layout(layout);
    render();
  }
  function refreshSnapshots() {
    const ids = enabled();
    const next = reduceNotchState(interaction, { type: "providers", ids });
    const changed = next !== interaction;
    interaction = next;
    notch.update(snaps, ids);
    if (changed) { render(); return; }
    if (!drag.dragging && syncActiveProviderCard()) requestSurface();
  }
  function updateActivities(acts: ProviderActivity[]) {
    latestActivities = acts;
    notch.activity(acts);
    providers.setActivities(acts);
    if (interaction.provider) render();
  }

  for (const el of [rail, detail]) {
    el.addEventListener("pointerenter", closeDelay.cancel, eventOptions);
    el.addEventListener("pointerleave", () => { if (!drag.dragging) closeDelay.schedule(); }, eventOptions);
  }
  rail.addEventListener("contextmenu", e => {
    e.preventDefault();
    if (drag.sessionId !== null) return;
    closeDelay.cancel();
    dispatch(interaction.settings ? { type: "reset" } : { type: "settings" });
  }, eventOptions);
  detail.addEventListener("contextmenu", e => e.preventDefault(), eventOptions);

  let gotReveal = false, gotActivity = false, gotSnapshots = false;
  unlisteners.push(
    await listen("liquid-backdrop-changed", () => liquidGlass.refresh()),
    await listen<boolean>("widget-visibility", ({ payload }) => liquidGlass.setVisible(payload)),
    await listen<DragNotice>("notch-drag", ({ payload }) => drag.notice(payload)),
    await listen<NotchLayout>("notch-layout", ev => { surface.sync(); paintLayout(ev.payload); }),
    await listen<boolean>("notch-reveal", ev => { gotReveal = true; notch.reveal(ev.payload); }),
    await listen<ProviderActivity[]>("provider-activity", ev => { gotActivity = true; updateActivities(ev.payload); }),
    await listen<ProviderSnapshot[]>("snapshots-updated", ev => { gotSnapshots = true; snaps = ev.payload; refreshSnapshots(); }),
    await listen<UpdateInfo>("update-ready", ev => onUpdateReady(ev.payload)),
    await win.onFocusChanged(({ payload }) => {
      logCaptureEvent("FOCUS", `onFocusChanged payload=${payload}`);
      if (!payload) { drag.cancel(); (document.activeElement as HTMLElement | null)?.blur(); closeDelay.schedule(); }
      else liquidGlass.relayout();
    }),
  );

  const initialSnaps = await invoke<ProviderSnapshot[]>("get_snapshots");
  if (!gotSnapshots) snaps = initialSnaps;
  const initialReveal = await invoke<boolean>("get_notch_reveal");
  if (!gotReveal) notch.reveal(initialReveal);
  const initialActivity = await invoke<ProviderActivity[]>("get_provider_activity");
  if (!gotActivity) updateActivities(initialActivity);
  refreshView();
  await surface.settled();
  await win.show();
  readyToCapture = true;
  liquidGlass.setEnabled(persisted.settings.theme === "glass" || persisted.settings.theme === "liquid");
  liquidGlass.relayout();
  const pendingUpdate = await invoke<UpdateInfo | null>("get_pending_update").catch(() => null);
  if (pendingUpdate) onUpdateReady(pendingUpdate);

  const observer = new ResizeObserver(() => { if (!detail.hidden && !interaction.settings) requestSurface(); });
  observer.observe(body);
  window.addEventListener("beforeunload", () => {
    observer.disconnect(); closeDelay.cancel(); events.abort();
    surface.destroy(); drag.destroy(); updateCard.destroy(); liquidGlass.destroy(); settings.destroy(); providers.destroy();
    for (const unlisten of unlisteners) unlisten();
  }, { once: true });
}
