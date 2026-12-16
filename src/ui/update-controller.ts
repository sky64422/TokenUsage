export type UpdatePhase = "idle" | "downloading" | "ready";
export interface UpdateInfo { current_version: string; version: string; }
export interface DownloadProgress { version: string; chunk_len: number; content_length: number | null; received: number; }
export interface UpdateState {
  readonly phase: UpdatePhase; readonly version: string | null; readonly hint: string;
  readonly busy: boolean; readonly error: string; readonly checked: boolean;
}
export interface UpdateDependencies {
  check: () => Promise<boolean>;
  listen: <T>(event: string, handler: (event: { payload: T }) => void) => Promise<() => void>;
  schedule: (callback: () => void, delay: number) => () => void;
  reportError: (message: string, error: unknown) => void;
}

export const UPDATE_DOWNLOADING = "다운로드 중…", UPDATE_CHECKING = "확인 중…", UPDATE_READY = "준비 완료";
export const UPDATE_FAILED = "업데이트 실패", UPDATE_RESTARTING = "재시작 중…";
const UPDATE_CURRENT = "최신 버전", CHECK_FEEDBACK_MS = 2500, MAX_DOWNLOAD_PROGRESS = 99;

export function createUpdateController(deps: UpdateDependencies) {
  let state: UpdateState = { phase: "idle", version: null, hint: "", busy: false, error: "", checked: false };
  let disposed = false, actionPending = false, cancelFeedback: (() => void) | undefined;
  const subscribers = new Set<(state: UpdateState) => void>();
  const unlisteners: Array<() => void> = [];

  const update = (changes: Partial<UpdateState>) => {
    if (disposed) return;
    state = { ...state, ...changes };
    for (const s of subscribers) s(state);
  };
  const on = <T>(event: string, handler: (payload: T) => void) => {
    void deps.listen<T>(event, ({ payload }) => { if (!disposed) handler(payload); })
      .then(un => { if (disposed) un(); else unlisteners.push(un); })
      .catch(err => deps.reportError(`${event} subscription failed`, err));
  };

  const clearFeedback = () => { cancelFeedback?.(); cancelFeedback = undefined; };
  on<UpdateInfo>("update-available", p => {
    if (p?.version) { clearFeedback(); update({ phase: "downloading", error: "", version: p.version, busy: false, hint: UPDATE_DOWNLOADING }); }
  });
  on<DownloadProgress>("update-download-progress", p => {
    if (!p?.version || state.phase === "ready") return;
    const pct = p.content_length && p.content_length > 0 && Number.isFinite(p.received)
      ? Math.max(0, Math.min(MAX_DOWNLOAD_PROGRESS, Math.round((p.received / p.content_length) * 100)))
      : null;
    const hint = pct !== null ? `${pct}% 다운로드` : UPDATE_DOWNLOADING;
    update({ phase: "downloading", version: p.version, busy: false, hint });
  });
  on<UpdateInfo>("update-ready", p => {
    if (p?.version) { clearFeedback(); update({ phase: "ready", error: "", version: p.version, busy: false, hint: UPDATE_READY }); }
  });
  on<unknown>("update-not-available", () => {
    clearFeedback();
    if (state.phase === "ready") return;
    update({ phase: "idle", version: null, busy: false, checked: true, error: "", hint: UPDATE_CURRENT });
  });
  on<unknown>("update-failed", p => {
    clearFeedback();
    update({ busy: false, phase: state.phase === "ready" ? "ready" : "idle", error: typeof p === "string" ? p : UPDATE_FAILED });
  });

  async function action(): Promise<void> {
    if (disposed || actionPending) return;
    const { phase: phaseAtClick, version } = state;
    if (phaseAtClick === "downloading") { update({ hint: UPDATE_DOWNLOADING }); return; }
    actionPending = true;
    cancelFeedback?.(); cancelFeedback = undefined;
    update({
      busy: true, checked: false, error: "",
      hint: phaseAtClick === "ready" ? (version ? `${version} 설치를 위해 재시작…` : UPDATE_RESTARTING) : UPDATE_CHECKING,
    });
    try {
      const hasUpdate = await deps.check();
      if (disposed) return;
      if (hasUpdate) {
        update({ busy: false, phase: state.phase === "idle" ? "downloading" : state.phase, hint: state.phase === "ready" ? state.hint : UPDATE_DOWNLOADING });
        return;
      }
      update({ phase: "idle", version: null, busy: false, hint: UPDATE_CURRENT, checked: true });
      cancelFeedback = deps.schedule(() => { cancelFeedback = undefined; if (state.phase === "idle") update({ checked: false }); }, CHECK_FEEDBACK_MS);
    } catch (error) {
      if (disposed) return;
      deps.reportError("check_for_updates failed", error);
      const errMsg = typeof error === "string" ? error : (error && typeof error === "object" && "message" in error ? String(error.message) : "업데이트 확인 실패");
      update({ busy: false, error: errMsg, ...(phaseAtClick === "ready" && version ? { phase: "ready", version } : {}) });
    } finally {
      actionPending = false;
    }
  }

  return {
    subscribe(subscriber: (state: UpdateState) => void) {
      if (!disposed) { subscribers.add(subscriber); subscriber(state); }
      return () => { subscribers.delete(subscriber); };
    },
    action,
    destroy() {
      if (disposed) return;
      disposed = true; cancelFeedback?.(); subscribers.clear();
      for (const un of unlisteners) un();
      unlisteners.length = 0;
    },
  };
}
