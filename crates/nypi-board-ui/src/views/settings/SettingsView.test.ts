// The model cards as they are drawn from the facts the board sends (decision D148), the
// Principal's card (the runner's selector, the model's name, and the fallback's switch), a
// prompt's row, and the Global Duty Review's one card. Drawn to text, so no browser is needed.
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { golden } from "@/api/golden";
import type { Action, GlobalReviewSetting, ModelSetting, Outcome, PrincipalSetting, SettingsView } from "@/api/types";
import { modelCardHref } from "@/lib/routes";
import { Prompt, ModelSlot } from "./SettingsView";
import { AutonomySection, cadenceLine, saveReview, standingLine } from "./Autonomy";

const view: SettingsView = golden.SettingsView[0];
const card = (setting: ModelSetting, principal?: PrincipalSetting, lit?: boolean) =>
  renderToStaticMarkup(createElement(ModelSlot, { setting, catalog: view.catalog, levels: view.levels, all: false, reload: () => {}, principal, lit }));
const draw = (key: string, principal?: PrincipalSetting) => card(view.models.find((m) => m.key === key)!, principal);
/** The text a reader sees: no tags, no attributes. */
const text = (html: string) => html.replace(/<[^>]+>/g, " ");

describe("a model's card", () => {
  it("is worded by its slot: the planes by their own names, the rest in the page's language", () => {
    const html = draw("chat.model");
    expect(html).toContain('<h3 class="h-card">Chat</h3>');
    expect(html).toContain("Lucia 与你对话时用的模型。");
    // Nothing of the board's former English copy is left to show.
    for (const gone of ["Conversation", "Planning", "Applies from", "the Work model"]) expect(html).not.toContain(gone);
  });
  it("says what runs without a model of its own by that part's name, in the chip and the selector", () => {
    const lookup: ModelSetting = { slot: "lookup", key: "chat.lookupModel", fallback: "chat", appliesFrom: "lookup" };
    const html = card(lookup);
    expect(html).toContain('title="当前：与 Chat 相同"');
    expect(html).toContain('<option value="" selected="">与 Chat 相同</option>');
    const guardian: ModelSetting = { slot: "guardian", key: "approval.guardian.model", fallback: "principal", appliesFrom: "request" };
    expect(card(guardian)).toContain("与 Principal 相同");
    for (const slot of golden.ModelSlot) {
      const drawn = text(card({ slot, key: `${slot}.model`, fallback: "work", appliesFrom: "task" }));
      expect(drawn).toContain("与 Worker 相同");
      // No half-English sentence: "与 the Work model 相同" was the defect.
      expect(drawn).not.toMatch(/\bthe\b|\bmodel\b/);
    }
  });
  it("needs a model where nothing stands in for one", () => {
    const work: ModelSetting = { slot: "work", key: "defaultModel", appliesFrom: "task" };
    const html = card(work);
    expect(html).toContain('title="当前：未选择"');
    expect(html).toContain('<option value="" disabled="" selected="">选择模型</option>');
  });
  it("runs Chat on the Worker's model until it is given one of its own", () => {
    // Decision D152: chat's model is a choice, never a switch, so its card is never the one that
    // asks for a model, and the choice can be taken back.
    const chat: ModelSetting = { slot: "chat", key: "chat.model", fallback: "work", appliesFrom: "turn" };
    const unset = card(chat);
    expect(unset).toContain('title="当前：与 Worker 相同"');
    expect(unset).toContain('<option value="" selected="">与 Worker 相同</option>');
    expect(unset).not.toContain("选择模型");
    const own = card({ ...chat, model: view.catalog[0].reference });
    expect(own).toContain('<option value="">与 Worker 相同</option>');
    expect(own).not.toContain('title="当前：与 Worker 相同"');
  });
  it("is at an address of its own, and marked while the address names it", () => {
    expect(modelCardHref("chat")).toBe("/settings#model-chat");
    expect(draw("chat.model")).toContain('<article id="model-chat"');
    expect(draw("chat.model")).not.toContain("ring-accent");
    expect(card(view.models[0], undefined, true)).toContain("ring-2 ring-accent/40");
  });
});

describe("a prompt's row", () => {
  const prompt = view.prompts[0];
  const row = (open: boolean) => renderToStaticMarkup(createElement(Prompt, { prompt, open, onToggle: () => {}, reload: () => {}, onDirty: () => {} }));
  it("is titled by its file, with what reads it as a line of its own", () => {
    const html = row(true);
    expect(html).toContain(`>${prompt.name}.md</span>`);
    // The English description stands alone: no Chinese label is put before it.
    expect(html).toContain(`<p class="text-xs text-ink-3" lang="en">${prompt.reads}</p>`);
    expect(html).not.toContain("读取方");
    for (const placeholder of prompt.placeholders ?? []) expect(html).toContain(placeholder);
    expect(html).not.toContain("style=");
  });
  it("shows the description beside the name only while it is shut", () => {
    expect(row(false).split(prompt.reads).length - 1).toBe(1);
    expect(row(true).split(prompt.reads).length - 1).toBe(1);
  });
});

describe("the Principal's card", () => {
  it("offers the runners, names the fallback model, and lets the fallback be turned off", () => {
    const html = draw("principal.model", view.principal);
    expect(html).toContain('<h3 class="h-card">Principal</h3>');
    expect(html).toContain("运行方");
    expect(html).toContain('<option value="auto" selected="">与任务相同（other）· 无法运行</option>');
    expect(html).toContain('<option value="other" disabled="">');
    expect(html).toContain('<option value="agy">agy</option>');
    expect(html).toContain("备用模型");
    expect(html).toMatch(/<input type="checkbox"[^>]*checked=""/);
    // What is wrong is the page's words for the board's fact, never an English sentence in them.
    expect(html).toContain("编码 Agent other 已关闭。在此之前，Principal 在备用模型上运行。");
    expect(html).not.toContain("turned off");
  });
  it("has no fallback to switch while NyPi's own loop runs", () => {
    const html = draw("principal.model", golden.SettingsView[1].principal);
    expect(html).toContain("直接在此模型上运行");
    expect(html).not.toContain("checkbox");
    expect(html).not.toContain("备用模型");
  });
  it("leaves the other cards as they were, and injects no style", () => {
    const html = draw("chat.model");
    expect(html).not.toContain("运行方");
    for (const drawn of [html, draw("principal.model", view.principal)]) expect(drawn).not.toContain("style");
  });
});

describe("the Global Duty Review card", () => {
  const review: GlobalReviewSetting = view.globalReview;
  const card = (setting: GlobalReviewSetting) => renderToStaticMarkup(createElement(AutonomySection, { review: setting, reload: () => {} }));
  const pressed = (html: string) => [...html.matchAll(/<button type="button" aria-pressed="(true|false)"[^>]*>([^<]+)<\/button>/g)].map((m) => `${m[2]}:${m[1]}`);

  it("is one card with a two-state switch and the rule of the two clocks, and nothing else to set", () => {
    const html = card(review);
    expect(html).toContain("全局履职复盘");
    expect(pressed(html)).toEqual(["关闭:false", "开启:true"]);
    expect(html).toContain("没有任务运行时，每 10 分钟复盘一次；任务持续运行时，每 1 小时复盘一次。");
    expect(html.match(/<article/g)).toHaveLength(1);
    for (const gone of ["<input", "<select", "Autopilot", "DMN", "GoalReview", "保存", "maxTokens", "cooldown"]) expect(html).not.toContain(gone);
    // Decision D146: the day's reviews are counted and never limited.
    for (const gone of ["上限", "明天恢复", "capped"]) expect(html).not.toContain(gone);
    expect(html).not.toContain("style");
  });

  it("shows the switch off as the board says it", () => {
    const html = card(golden.SettingsView[1].globalReview);
    expect(pressed(html)).toEqual(["关闭:true", "开启:false"]);
    expect(html).toContain("已关闭：不会自动复盘");
  });

  it("reads the clocks from the wire, never from the page", () => {
    expect(cadenceLine({ quietMinutes: 15, periodicMinutes: 90 })).toBe("没有任务运行时，每 15 分钟复盘一次；任务持续运行时，每 90 分钟复盘一次。");
    expect(cadenceLine({ quietMinutes: 10, periodicMinutes: 120 })).toContain("每 2 小时复盘一次");
  });

  it("says what comes of the switch, on and off", () => {
    const now = Date.parse("2026-11-30T09:40:00Z");
    const on = (more: Partial<GlobalReviewSetting> = {}) => standingLine({ ...review, enabled: true, ...more }, now);
    expect(on()).toBe("今日已复盘 3 次，上次 20 分钟前（已处理）。");
    expect(on({ reviewsToday: 0, lastAt: undefined, lastOutcome: undefined })).toBe("今日尚未复盘。");
    expect(on({ lastOutcome: "nothing" })).toContain("（无需处理）");
    expect(on({ lastOutcome: "failed" })).toContain("（未能完成）");
    const off = standingLine({ ...review, enabled: false }, now);
    expect(off).toBe("已关闭：不会自动复盘。需要时运行 nypi review run，请 Principal 复盘一次。");
    // Decision D149: a review is the Principal's alone, and no line names the command by its
    // older word. Decision D152: every home has a Principal, so no line says it is missing.
    for (const line of [on(), off]) expect(line).not.toMatch(/nypi dmn|手动复盘一次|Chat 模型/);
    // However many there were today, it is said as a count and nothing more (decision D146).
    expect(on({ reviewsToday: 144 })).toBe("今日已复盘 144 次，上次 20 分钟前（已处理）。");
  });

  it("saves the switch as one action the moment it is pressed", async () => {
    const sent: Action[] = [];
    const send = (ok: boolean) => async (action: Action) => {
      sent.push(action);
      const outcome: Outcome = ok ? { code: "reviewSaved", enabled: action.action === "setGlobalReview" && action.enabled } : { code: "notSaved" };
      return { ok, outcome, detail: "" };
    };
    expect(await saveReview(false, send(true))).toBe(true);
    expect(await saveReview(true, send(true))).toBe(true);
    expect(await saveReview(true, send(false))).toBe(false);
    expect(sent).toEqual([
      { action: "setGlobalReview", enabled: false },
      { action: "setGlobalReview", enabled: true },
      { action: "setGlobalReview", enabled: true },
    ]);
  });
});
