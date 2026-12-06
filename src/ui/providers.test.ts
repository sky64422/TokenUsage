import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { mountProviders, tokenModelsForWindow } from "./providers";
import type { ProviderSnapshot, TokenPeriod, TokenUsageSnapshot, UsageWindow } from "./types";

const reset = "2099-10-18T05:00:00Z";
const counts = { input: 100, output: 20, cache_read: 50, cache_write: null, reasoning: null };
const period = (model: string): TokenPeriod => ({ models: [{ model, counts }], totals: counts });
const quota = (o: Partial<UsageWindow> = {}): UsageWindow => ({
  kind: "weekly", label: "week", used: 40, limit: 100, unit: "percent", used_percent: 40, resets_at: reset, ...o,
});
type TokenWindow = NonNullable<TokenUsageSnapshot["windows"]>[number];
const recorded = (model: string, o: Partial<TokenWindow> = {}): TokenWindow => ({ kind: "weekly", resets_at: reset, usage: period(model), ...o });
const snapshot = (windows: UsageWindow[], tokens: TokenWindow[], o: Partial<ProviderSnapshot> = {}): ProviderSnapshot => ({
  provider_id: "claude", display_name: "Claude", windows, status: "ok", source: "vendor",
  as_of: reset, message: null, primary_resets_at: reset, primary_used_percent: 40,
  token_usage: { source: "local_records", status: "ready", as_of: reset, today: period("today"), week: period("week"), month: period("month"), windows: tokens },
  ...o,
});

describe("recorded model attribution to vendor windows", () => {
  it("distinguishes Claude labels, AGY family groups, legacy unique windows, and rolling5h aliases", () => {
    const opus = quota({ label: "Opus week" }), sonnet = quota({ label: "Sonnet week" });
    const claude = snapshot([opus, sonnet], [recorded("sonnet", { label: "Sonnet week" }), recorded("opus", { label: "Opus week" })]);
    expect(tokenModelsForWindow(claude, opus)?.models[0].model).toBe("opus");
    expect(tokenModelsForWindow(claude, sonnet)?.models[0].model).toBe("sonnet");

    const gemini = quota({ group: "Gemini" }), agyClaude = quota({ group: "Claude" });
    const agy = snapshot([gemini, agyClaude], [recorded("claude", { group: "Claude" }), recorded("gemini", { group: "Gemini" })]);
    expect(tokenModelsForWindow(agy, gemini)?.models[0].model).toBe("gemini");
    expect(tokenModelsForWindow(agy, agyClaude)?.models[0].model).toBe("claude");
    agy.token_usage!.windows = [recorded("unknown", { group: null })];
    expect(tokenModelsForWindow(agy, gemini)).toBeUndefined();

    const tz = quota({ resets_at: "2099-10-18T14:00:00+09:00" });
    expect(tokenModelsForWindow(snapshot([tz], [recorded("legacy", { group: null })]), tz)?.models[0].model).toBe("legacy");

    const r5 = quota({ kind: "rolling_5h", label: "5h" });
    expect(tokenModelsForWindow(snapshot([r5], [recorded("gpt-4o", { kind: "rolling5h", label: "5h" })]), r5)?.models[0].model).toBe("gpt-4o");
  });

  it("rejects ambiguous, mismatched, unsupported, or unavailable windows", () => {
    const w = quota();
    expect(tokenModelsForWindow(snapshot([w], [recorded("a"), recorded("b")]), w)).toBeUndefined();
    expect(tokenModelsForWindow(snapshot([w, quota({ label: "other" })], [recorded("legacy")]), w)).toBeUndefined();
    expect(tokenModelsForWindow(snapshot([w], [recorded("x", { label: "Opus week" })]), w)).toBeUndefined();
    expect(tokenModelsForWindow(snapshot([w], [recorded("x", { resets_at: "2099-10-19T05:00:00Z" })]), w)).toBeUndefined();
    const inv = quota({ resets_at: "invalid" });
    expect(tokenModelsForWindow(snapshot([inv], [recorded("x", { resets_at: "invalid" })]), inv)).toBeUndefined();
    const mo = quota({ kind: "monthly" });
    expect(tokenModelsForWindow(snapshot([mo], [recorded("x", { kind: "monthly" })]), mo)).toBeUndefined();
    const unavail = snapshot([w], [recorded("x")]);
    unavail.token_usage!.status = "unavailable";
    expect(tokenModelsForWindow(unavail, w)).toBeUndefined();
  });
});

class MockEl {
  className = ""; hidden = false; _html = ""; children: MockEl[] = []; dataset: Record<string, string> = {};
  classList = { add() {}, remove() {}, toggle() {}, contains: () => false };
  constructor(public tagName = "div") {}
  get innerHTML() { return this._html; }
  set innerHTML(v: string) {
    this._html = v;
    if (v.includes("provider-list") && v.includes("empty-state")) {
      const e = new MockEl(); e.className = "empty-state";
      const l = new MockEl(); l.className = "provider-list";
      this.children = [e, l];
    }
  }
  append(...n: MockEl[]) { this.children.push(...n); }
  replaceChildren(...n: MockEl[]) { this.children = [...n]; }
  addEventListener() {} setAttribute() {} removeAttribute() {}
  querySelector<T = MockEl>(sel: string): T | null {
    return (sel === ".provider-list" || sel === ".empty-state"
      ? this.children.find(c => c.className === sel.slice(1)) ?? null : new MockEl()) as unknown as T;
  }
  querySelectorAll() { return []; }
}

function renderCard(snap: ProviderSnapshot) {
  const onResize = vi.fn();
  const root = new MockEl();
  mountProviders(root as unknown as HTMLElement, onResize).setSnapshots([snap]);
  return { onResize, html: root.querySelector<MockEl>(".provider-list")!.children[0].children[0].innerHTML };
}

describe("provider card DOM rendering and model legends", () => {
  beforeEach(() => vi.stubGlobal("document", { createElement: (t: string) => new MockEl(t), activeElement: null }));
  afterEach(() => vi.unstubAllGlobals());

  it.each(["rolling5h", "rolling_5h"] as const)("renders model legend and triggers onResize for %s", kind => {
    const { onResize, html } = renderCard(snapshot([quota({ kind, label: "5h", used_percent: 50 })], [recorded("claude-3-5-sonnet-20241022", { kind: "rolling5h", label: "5h" })]));
    expect(onResize).toHaveBeenCalled();
    expect(html).toContain("token-model-legend");
    expect(html).toContain("token-model-dot");
    expect(html).toContain("3.5 Sonnet");
  });

  it("renders multi-model weekly legend, consolidates 3.8 Flash variants, omits idle legend, and groups AGY", () => {
    const multi = renderCard(snapshot([quota({ used_percent: 75 })], [{
      kind: "weekly", label: "week", resets_at: reset,
      usage: {
        models: [
          { model: "claude-3-5-sonnet-20241022", counts: { ...counts, input: 800, output: 200 } },
          { model: "claude-3-opus-20240229", counts: { ...counts, input: 200, output: 50 } },
        ],
        totals: { ...counts, input: 1000, output: 250 },
      },
    }])).html;
    expect(multi).toContain("3.5 Sonnet");
    expect(multi).toContain("3 Opus");
    expect((multi.match(/token-model-dot/g) || []).length).toBe(2);

    const flash = renderCard(snapshot([quota({ kind: "rolling5h", label: "5h", used_percent: 65, group: "Gemini" })], [{
      kind: "rolling5h", label: "5h", group: "Gemini", resets_at: reset,
      usage: {
        models: [
          { model: "gemini-3.8-flash-high", counts: { ...counts, input: 12000, output: 400 } },
          { model: "gemini-3.8-flash-tiered", counts: { ...counts, input: 8000, output: 200 } },
        ],
        totals: { ...counts, input: 20000, output: 600 },
      },
    }], { provider_id: "agy", display_name: "Antigravity" })).html;
    expect(flash).toContain("3.8 Flash");
    expect(flash).not.toContain("3.8 Flash High");
    expect((flash.match(/token-legend-item/g) || []).length).toBe(1);

    expect(renderCard(snapshot([quota({ kind: "rolling5h", label: "5h", used_percent: 0 })], [])).html).not.toContain("token-model-legend");

    const agyGroups = renderCard(snapshot([
      quota({ kind: "rolling5h", label: "5h", used_percent: 30, group: "Gemini" }),
      quota({ kind: "weekly", label: "Week", used_percent: 0, group: "Claude" }),
      quota({ kind: "weekly", label: "Week", used_percent: 100, group: "Argon" }),
    ], [], { provider_id: "agy", display_name: "Antigravity", token_usage: undefined })).html;
    for (const label of ["Gemini", "Claude", "Argon", "Antigravity"]) expect(agyGroups).toContain(label);
  });
});
