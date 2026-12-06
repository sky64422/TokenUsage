import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { applyPanelOpacity } from "./opacity";
import { mountProviders } from "./providers";
import { mountSettingsPanel } from "./settings-panel";
import { mountNotch, position } from "./notch";
import { createNotchSurface } from "./notch-surface";
import { mountNotchDrag } from "./notch-drag";
import { mountLiquidGlass } from "./liquid-glass";
import { mountUpdateCard } from "./update-card";
import { logCaptureEvent } from "./capture-log";
import type { DragNotice } from "./notch-drag";
import {
  createCloseDelay,
  initialNotchState,
  reduceNotchState,
} from "./notch-state";
import type { NotchEvent } from "./notch-state";
import { PROVIDER_IDS } from "./types";
import type {
  AppSettings,
  PersistedState,
  ProviderSnapshot,
  ProviderActivity,
  NotchLayout,
  DiagnosticsSnapshot,
  UpdateInfo,
} from "./types";

const SURFACE_PADDING = 36; // 16px padding and 1px border on both sides + 2px headroom.
export async function mountApp(root: HTMLElement): Promise<void> {
  root.innerHTML = `<div class="notch-shell"><nav class="notch" aria-label="AI usage"></nav><section class="notch-detail" aria-label="Usage detail" hidden><div class="detail-body"><div class="detail-quota"><div class="quota-root"></div></div><div class="detail-settings" hidden><div class="settings-root"></div></div><div class="detail-update" hidden><div class="update-root"></div></div><p class="notch-error" role="status" hidden></p></div></section></div>`;
  const shell = root.querySelector<HTMLElement>(".notch-shell")!;
  const rail = root.querySelector<HTMLElement>(".notch")!;
  const detail = root.querySelector<HTMLElement>(".notch-detail")!;
  const body = root.querySelector<HTMLElement>(".detail-body")!;
  const quota = root.querySelector<HTMLElement>(".detail-quota")!;
  const settingsArea = root.querySelector<HTMLElement>(".detail-settings")!;
  const errorEl = root.querySelector<HTMLElement>(".notch-error")!;
  let persisted = await invoke<PersistedState>("get_state");
  let snaps: ProviderSnapshot[] = [];
  let latestActivities: ProviderActivity[] = [];
  let interaction = initialNotchState();
  let layout: NotchLayout | undefined;
  let lastQuota = "";
  let beforeDrag = initialNotchState();
  const win = getCurrentWindow();
  const enabled = () =>
    PROVIDER_IDS.filter((id) => persisted.settings[id].enabled);
  const fail = (e: unknown) => {
    console.error(e);
    errorEl.textContent = String(e);
    errorEl.hidden = false;
  };
  const events = new AbortController();
  const eventOptions = { signal: events.signal };
  const unlisteners: Array<() => void> = [];
  const surface = createNotchSurface({
    send: request => invoke<NotchLayout>("set_notch_surface", { ...request }),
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
        if (event.active) {
          interaction = beforeDrag.settings || beforeDrag.pinned ? beforeDrag : initialNotchState();
        }
        if (event.error) { fail(event.error); interaction = { ...interaction, settings: true }; }
      }
      render();
    },
    fail,
  });
  const closeDelay = createCloseDelay(() => {
    if (drag.sessionId === null)
      dispatch({ type: "leave" });
  });
  let latestUpdateInfo: UpdateInfo | null = null;
  let dismissedVersion: string | null = null;
  function onUpdateReady(info: UpdateInfo) {
    latestUpdateInfo = info;
    if (dismissedVersion !== null && dismissedVersion === info.version) {
      return;
    }
    if (dismissedVersion !== null && dismissedVersion !== info.version) {
      dismissedVersion = null;
    }
    updateCard.setUpdate(info);
    notch.setUpdateReady(true, info.version);
  }

  const updateArea = root.querySelector<HTMLElement>(".detail-update")!;
  const updateCard = mountUpdateCard(
    root.querySelector<HTMLElement>(".update-root")!,
    {
      onConfirm: () => {
        dispatch({ type: "reset" });
      },
      onDismiss: () => {
        dismissedVersion = latestUpdateInfo?.version ?? null;
        notch.setUpdateReady(false);
        dispatch({ type: "reset" });
      },
    },
  );
  let notch!: ReturnType<typeof mountNotch>;
  notch = mountNotch(rail, {
    hover: (id) => {
      if (drag.dragging || !persisted.settings.hover_detail) return;
      closeDelay.cancel();
      dispatch({ type: "hover", id });
    },
    pin: (id) => {
      if (interaction.provider === id && interaction.pinned) {
        dispatch({ type: "reset" });
      } else {
        dispatch({ type: "pin", id });
      }
    },
    hoverUpdate: () => {
      if (drag.dragging || !persisted.settings.hover_detail) return;
      closeDelay.cancel();
      dispatch({ type: "update" });
    },
    clickUpdate: () => {
      closeDelay.cancel();
      if (interaction.update) {
        dispatch({ type: "reset" });
      } else {
        dispatch({ type: "update" });
      }
    },
  });
  const providers = mountProviders(
    root.querySelector<HTMLElement>(".quota-root")!,
    () => { if (interaction.provider && !interaction.settings) requestSurface(); },
  );
  const liquidGlass = mountLiquidGlass(shell, rail, detail);
  unlisteners.push(await listen("liquid-backdrop-changed", () => liquidGlass.refresh()));
  unlisteners.push(await listen<boolean>("widget-visibility", ({payload}) => liquidGlass.setVisible(payload)));
  let readyToCapture = false;
  function applyAppearanceClasses(st: AppSettings) {
    shell.dataset.theme = st.theme ?? "liquid";

    if (readyToCapture) {
      liquidGlass.setEnabled(st.theme === "glass" || st.theme === "liquid");
    }
    const showAnim = st.show_orbit !== false || st.show_icon_glow !== false;
    rail.classList.toggle("hide-orbit", !showAnim);
    rail.classList.toggle("hide-icon-glow", !showAnim);
  }
  applyAppearanceClasses(persisted.settings);

  applyPanelOpacity(shell, persisted.settings.opacity);
  const settings = mountSettingsPanel(
    root.querySelector<HTMLElement>(".settings-root")!,
    persisted.settings,
    {
      onTheme: async theme => {
        await invoke("set_theme", { theme });
        persisted.settings.theme = theme;
        applyAppearanceClasses(persisted.settings);
      },
      onAutostart: async (v) => {
        await invoke("set_autostart", { enabled: v });
        persisted.settings.autostart = v;
      },
      onHoverDetail: async (v) => {
        await invoke("set_hover_detail", { enabled: v });
        persisted.settings.hover_detail = v;
      },
      onAlwaysShowNotch: async (v) => {
        await invoke("set_always_show_notch", { enabled: v });
        persisted.settings.always_show_notch = v;
      },
      onShowAnimation: async (v) => {
        await invoke("set_show_animation", { enabled: v });
        persisted.settings.show_orbit = v;
        persisted.settings.show_icon_glow = v;
        applyAppearanceClasses(persisted.settings);
      },
      onOpacityChange: (opacity) => {
        applyPanelOpacity(shell, opacity);
        if (Math.abs(persisted.settings.opacity - opacity) < 1e-6) return;
        persisted.settings.opacity = opacity;
        void invoke("set_opacity", { opacity }).catch(error => console.error("Opacity save failed", error));
      },
      onProviderEnabled: async (provider, isEnabled) => {
        try {
          if (persisted?.settings) {
            persisted.settings[provider].enabled = isEnabled;
          }
          snaps = await invoke("set_provider_enabled", {
            provider,
            enabled: isEnabled,
          });
          persisted = await invoke("get_state");
          refreshView();
        } catch (e) {
          persisted = await invoke<PersistedState>("get_state").catch(() => persisted);
          refreshView();
          throw e;
        }
      },
      onClose: () => {
        dispatch({ type: "reset" });
      },
      onDiagnostics: async () => {
        const diag = await invoke<DiagnosticsSnapshot>("get_diagnostics");
        await navigator.clipboard.writeText(diag.lines.join("\n"));
      },
      onQuit: () => {
        void invoke("quit_app").catch(fail);
      },
      onTabChange: () => {
        if (interaction.settings) requestSurface();
      },
    },
    await getVersion(),
  );
  settings.show();

  let lastLayoutKey = "";
  let lastDetailRadius = "";
  let lastScaleVar = "";
  let lastContentScale = -1;
  let lastMonitorScale = -1;
  let lastExpandedProvider: string | null = null;
  let lastExpandedTarget: number | null = null;
  function paintLayout(next: NotchLayout) {
    const key = `${next.edge}:${next.scale}:${next.notch.x},${next.notch.y},${next.notch.width},${next.notch.height}:${next.window.x},${next.window.y},${next.window.width},${next.window.height}:${next.detail ? `${next.detail.x},${next.detail.y},${next.detail.width},${next.detail.height}` : "none"}`;
    if (key === lastLayoutKey) return;
    lastLayoutKey = key;
    layout = next;
    notch.layout(next);
    if (shell.dataset.edge !== next.edge) shell.dataset.edge = next.edge;
    const radiusVal = `${next.metrics.detail_radius}px`;
    if (radiusVal !== lastDetailRadius) {
      lastDetailRadius = radiusVal;
      shell.style.setProperty("--detail-radius", radiusVal);
    }
    const currentScale = next.metrics.content_scale ?? 1;
    const scaleVal = String(currentScale);
    if (scaleVal !== lastScaleVar) {
      lastScaleVar = scaleVal;
      shell.style.setProperty("--notch-scale", scaleVal);
    }
    if (next.detail) position(detail, next.detail, next);
    if (readyToCapture) liquidGlass.relayout();

    const scaleChanged =
      (lastContentScale !== -1 && Math.abs(lastContentScale - currentScale) > 0.001) ||
      (lastMonitorScale !== -1 && Math.abs(lastMonitorScale - next.scale) > 0.001);
    lastContentScale = currentScale;
    lastMonitorScale = next.scale;
    if (scaleChanged && !drag.dragging && (interaction.settings || interaction.provider !== null)) {
      requestSurface();
    }
  }
  function requestSurface() {
    const expanded = !drag.dragging && (interaction.settings || interaction.update || interaction.provider !== null);
    const scale = layout?.metrics.content_scale ?? 1;
    const height = !expanded
      ? 0
      : interaction.settings
        ? settings.getContentHeight(scale)
        : Math.ceil(Math.max(body.offsetHeight, body.scrollHeight) + SURFACE_PADDING * scale);
    let target: number | null = null;
    if (interaction.update) {
      const inset = layout?.metrics.inset ?? 44;
      target = inset / 2;
    } else if (interaction.provider && !interaction.settings) {
      const cell = root.querySelector<HTMLElement>(
        `.notch-cell[data-id="${interaction.provider}"]`,
      );
      if (cell && cell.offsetHeight > 0) {
        const vertical = layout ? layout.edge === "left" || layout.edge === "right" : true;
        target = vertical
          ? cell.offsetTop + cell.offsetHeight / 2
          : cell.offsetLeft + cell.offsetWidth / 2;
      } else {
        const ids = enabled();
        const index = ids.indexOf(interaction.provider);
        if (index >= 0) {
          const cellSize = layout?.metrics.cell ?? 70;
          const inset = layout?.metrics.inset ?? 6;
          target = inset + index * cellSize + cellSize / 2;
        }
      }
    }
    if (
      expanded
      && !interaction.settings
      && !interaction.update
      && interaction.provider !== null
      && interaction.provider === lastExpandedProvider
      && target === lastExpandedTarget
      && !detail.hidden
      && layout?.detail
      && layout.edge !== "bottom"
    ) {
      const currentTop = (layout.detail.y - layout.window.y) / layout.scale;
      const maxHeight = layout.window.height / layout.scale;
      const minHeight = Math.ceil(48 * scale);
      if (height >= minHeight && currentTop + height <= maxHeight) {
        const nextHeight = `${height}px`;
        if (detail.style.height !== nextHeight) {
          detail.style.height = nextHeight;
          if (readyToCapture) liquidGlass.relayout();
        }
      }
    }
    lastExpandedProvider = expanded && !interaction.settings && !interaction.update ? interaction.provider : null;
    lastExpandedTarget = target;
    surface.request({ expanded, height, target, providers: enabled() });
  }

  function render() {
    notch.select(interaction.settings || drag.dragging || interaction.update ? null : interaction.provider, interaction.pinned);
    detail.hidden = drag.dragging || (!interaction.settings && !interaction.provider && !interaction.update);
    settingsArea.hidden = !interaction.settings;
    detail.classList.toggle("is-settings", interaction.settings);
    quota.hidden = interaction.settings || Boolean(interaction.update);
    updateArea.hidden = !interaction.update;
    if (interaction.provider && !interaction.settings && !interaction.update) {
      const snap = snaps.find((s) => s.provider_id === interaction.provider);
      const act = latestActivities.find((a) => a.provider_id === interaction.provider)?.state;
      let key: string;
      if (snap) {
        const { as_of: _asOf, token_usage, ...rest } = snap;
        const tu = token_usage ? (({ as_of: _tuAsOf, ...t }) => t)(token_usage) : null;
        key = `${JSON.stringify([rest, tu])}:${act}`;
      } else {
        key = `none:${act}`;
      }
      if (key !== lastQuota) {
        providers.setSnapshots(snap ? [snap] : []);
        lastQuota = key;
      }
    }
    requestSurface();
  }
  function dispatch(event: NotchEvent) {
    interaction = reduceNotchState(interaction, event);
    render();
  }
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
    const nextInteraction = reduceNotchState(interaction, { type: "providers", ids });
    const interactionChanged = nextInteraction !== interaction;
    interaction = nextInteraction;
    notch.update(snaps, ids);
    if (interactionChanged) {
      render();
      return;
    }
    if (interaction.provider && !interaction.settings && !interaction.update && !drag.dragging) {
      const snap = snaps.find((s) => s.provider_id === interaction.provider);
      const act = latestActivities.find((a) => a.provider_id === interaction.provider)?.state;
      let key: string;
      if (snap) {
        const { as_of: _asOf, token_usage, ...rest } = snap;
        const tu = token_usage ? (({ as_of: _tuAsOf, ...t }) => t)(token_usage) : null;
        key = `${JSON.stringify([rest, tu])}:${act}`;
      } else {
        key = `none:${act}`;
      }
      if (key !== lastQuota) {
        providers.setSnapshots(snap ? [snap] : []);
        lastQuota = key;
        requestSurface();
      }
    }
  }
  for (const el of [rail, detail]) {
    el.addEventListener("pointerenter", closeDelay.cancel, eventOptions);
    el.addEventListener("pointerleave", () => {
      if (!drag.dragging) closeDelay.schedule();
    }, eventOptions);
  }
  unlisteners.push(await listen<DragNotice>("notch-drag", ({ payload }) => drag.notice(payload)));
  function openSettings() {
    if (drag.sessionId !== null) return;
    closeDelay.cancel();
    if (interaction.settings) {
      dispatch({ type: "reset" });
    } else {
      dispatch({ type: "settings" });
    }
  }
  rail.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    openSettings();
  }, eventOptions);
  detail.addEventListener("contextmenu", (e) => {
    e.preventDefault();
  }, eventOptions);
  unlisteners.push(await listen<NotchLayout>("notch-layout", (ev) => paintLayout(ev.payload)));
  unlisteners.push(await listen<boolean>("notch-reveal", (ev) => notch.reveal(ev.payload)));
  function updateActivities(acts: ProviderActivity[]) {
    latestActivities = acts;
    notch.activity(acts);
    providers.setActivities(acts);
    if (interaction.provider) render();
  }
  unlisteners.push(await listen<ProviderActivity[]>("provider-activity", (ev) => updateActivities(ev.payload)));
  unlisteners.push(await listen<ProviderSnapshot[]>("snapshots-updated", (ev) => {
    snaps = ev.payload;
    refreshSnapshots();
  }));
  unlisteners.push(await listen<UpdateInfo>("update-ready", (ev) => {
    onUpdateReady(ev.payload);
  }));
  unlisteners.push(await win.onFocusChanged(({ payload }) => {
    logCaptureEvent("FOCUS", `onFocusChanged payload=${payload}`);
    if (!payload) {
      drag.cancel();
      (document.activeElement as HTMLElement | null)?.blur();
      closeDelay.schedule();
    } else {
      liquidGlass.relayout();
    }
  }));
  snaps = await invoke("get_snapshots");
  notch.reveal(await invoke<boolean>("get_notch_reveal"));
  updateActivities(await invoke<ProviderActivity[]>("get_provider_activity"));
  refreshView();
  await surface.settled();
  await win.show();
  readyToCapture = true;
  liquidGlass.setEnabled(persisted.settings.theme === "glass" || persisted.settings.theme === "liquid");
  liquidGlass.relayout();
  const pendingUpdate = await invoke<UpdateInfo | null>("get_pending_update").catch(() => null);
  if (pendingUpdate) {
    onUpdateReady(pendingUpdate);
  }
  const observer = new ResizeObserver(() => {
    if (!detail.hidden && !interaction.settings) requestSurface();
  });
  observer.observe(body);
  window.addEventListener("beforeunload", () => {
    observer.disconnect();
    closeDelay.cancel();
    events.abort();
    surface.destroy();
    drag.destroy();
    updateCard.destroy();
    liquidGlass.destroy();
    settings.destroy();
    for (const unlisten of unlisteners) unlisten();
  }, { once: true });
}
