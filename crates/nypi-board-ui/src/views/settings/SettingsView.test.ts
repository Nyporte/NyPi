// The model cards as they are drawn from the facts the board sends (decision D148), the
// Principal's card (the runner's selector, the model's name, and the fallback's switch), a
// prompt's row, and the Global Duty Review's one card. Drawn to text, so no browser is needed.
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { golden } from "@/api/golden";
import type { Action, GlobalReviewSetting, HarnessModels, ModelSetting, Outcome, SettingsView } from "@/api/types";
import { modelCardHref } from "@/lib/routes";
import { RunnerCard } from "./RunnerCard";
import { Prompt, ModelSlot } from "./SettingsView";
import { AutonomySection, cadenceLine, saveReview, standingLine } from "./Autonomy";

const view: SettingsView = golden.SettingsView[0];
const card = (setting: ModelSetting, lit?: boolean) =>
  renderToStaticMarkup(createElement(ModelSlot, { setting, catalog: view.catalog, levels: view.levels, all: false, reload: () => {}, lit }));
const draw = (key: string) => card(view.models.find((m) => m.key === key)!);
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
    expect(card(view.models[0], true)).toContain("ring-2 ring-accent/40");
  });
});

// A probe is a snapshot for this visit. A saved model remains visible during an outage.
describe("ordered executor cards", () => {
  for (const role of ["worker", "principal"] as const) {
    it(`shows the ${role} order and separates live model choices from saved choices`, () => {
      const setting: ModelSetting = role === "worker"
        ? { slot: "work", key: "defaultModel", appliesFrom: "task" }
        : { slot: "principal", key: "principal.model", fallback: "work", appliesFrom: "activation" };
      const drawVisit = (probing: boolean) => renderToStaticMarkup(createElement(RunnerCard, {
        role, setting, config: { order: ["codex", "agy"], models: { agy: "saved", codex: "fresh" }, thinking: { agy: null, codex: "high" } },
        probe: { data: { agents: { codex: { state: "ready", models: ["fresh", "new"], levels: ["low", "high"], pinned: {} },
          agy: { state: "unavailable", detail: "signed out" } } }, error: null, stale: false, loading: probing,
          reload: () => {}, set: () => {} }, catalog: view.catalog, levels: view.levels, all: false, loading: false,
        harnesses: [], reload: () => {}, lit: false,
      }));
      const html = drawVisit(false);
      // Returning to the tab must keep the offline model editor until its next catalog arrives.
      const refreshing = drawVisit(true);
      expect(refreshing).toContain('<input aria-label="agy 模型"');
      expect(refreshing).toContain('<select aria-label="codex 模型"');
      expect(html.indexOf('aria-label="codex 模型"')).toBeLessThan(html.indexOf('aria-label="agy 模型"'));
      for (const item of ["重新探测", "已连接", "无法连接", "signed out", 'value="saved"', "留空使用执行器默认模型", 'value="new"', "添加执行器"])
        expect(html).toContain(item);
      expect(html).not.toContain('aria-label="NyPi 内置循环 模型"');
    });
  }
});

// Decision D219: every executor row sets its own thinking level beside its model.
describe("an executor's thinking level", () => {
  const ready: HarnessModels = { state: "ready", models: ["model-c", "model-c-xhigh"], levels: ["low", "xhigh"], pinned: { "model-c-xhigh": "xhigh" } };
  const drawCard = (role: "worker" | "principal", models: Record<string, string | null>, thinking: Record<string, string | null>) => {
    const setting: ModelSetting = role === "worker"
      ? { slot: "work", key: "defaultModel", appliesFrom: "task", thinkingKey: "defaultThinking", thinking: "medium" }
      : { slot: "principal", key: "principal.model", fallback: "work", appliesFrom: "activation", thinkingKey: "principal.thinking", thinking: "high" };
    return renderToStaticMarkup(createElement(RunnerCard, {
      role, setting, config: { order: ["codex", "agy", "native"], models, thinking },
      probe: { data: { agents: { codex: ready, agy: { state: "unavailable", detail: "offline" } } }, error: null, stale: false,
        loading: false, reload: () => {}, set: () => {} },
      catalog: view.catalog, levels: ["off", "low", "medium", "high", "xhigh", "max"], all: false, loading: false,
      harnesses: [], reload: () => {}, lit: false,
    }));
  };
  /** The options of the selector labelled `name`, as `value:text`, the selected one starred. */
  const options = (html: string, name: string) => {
    const select = html.slice(html.indexOf(`<select aria-label="${name}"`));
    return [...select.slice(0, select.indexOf("</select>")).matchAll(/<option value="([^"]*)"( disabled="")?( selected="")?>([^<]*)<\/option>/g)]
      .map((m) => `${m[1]}:${m[4]}${m[3] ? "*" : ""}`);
  };

  it("offers what a harness advertises, NyPi's own levels offline, and keeps a saved level outside them", () => {
    const html = drawCard("worker", { codex: null }, { codex: "max", agy: "medium" });
    expect(options(html, "codex 思考强度")).toEqual([":执行器默认", "max:max（已配置）*", "low:low", "xhigh:xhigh"]);
    expect(options(html, "agy 思考强度")).toEqual([":执行器默认", "off:off", "low:low", "medium:medium*", "high:high", "xhigh:xhigh", "max:max"]);
    // Native's level is the Worker slot's own, with no harness default to fall back to.
    expect(options(html, "NyPi 内置循环 思考强度")[0]).toBe("off:off");
    expect(options(html, "NyPi 内置循环 思考强度")).toContain("medium:medium*");
  });

  it("falls back to the Principal's own level, named, where a harness has none", () => {
    const html = drawCard("principal", { codex: null }, { codex: null, agy: "low" });
    expect(options(html, "codex 思考强度")[0]).toBe(":与内置循环相同（high）*");
    expect(options(html, "agy 思考强度")).toContain("low:low*");
  });

  it("says when the chosen model's id fixes the level", () => {
    expect(drawCard("principal", { codex: "model-c-xhigh" }, { codex: "low" })).toContain("模型 ID 已固定 xhigh，此项暂不生效");
    expect(drawCard("principal", { codex: "model-c" }, { codex: "low" })).not.toContain("已固定");
  });

  it("has no plane-wide level below the rows", () => {
    const html = drawCard("worker", {}, {});
    expect(html).not.toContain("内置循环思考强度");
    expect(html.match(/思考强度<\/span>/g)).toHaveLength(3);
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
    // The history payload is independent of the switch and may be empty on a new home.
    const last = { at: "2026-11-30T09:20:00Z", why: "quiet", outcome: "note", tokens: 0, cost: 0, task: null, note: null, traceId: null } as const;
    expect(standingLine({ usedToday: 3, passes: [last] }, now)).toBe("今日已复盘 3 次，上次 20 分钟前（已处理）。");
    expect(standingLine({ usedToday: 0, passes: [] }, now)).toBe("今日尚未复盘。");
    expect(standingLine({ usedToday: 2, passes: [{ ...last, outcome: "nothing" }] }, now)).toContain("（无需处理）");
    expect(standingLine({ usedToday: 144, passes: [{ ...last, outcome: "failed" }] }, now)).toBe("今日已复盘 144 次，上次 20 分钟前（未能完成）。");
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
