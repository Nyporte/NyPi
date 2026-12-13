// The model cards as they are drawn from the facts the board sends (decision D148), the
// Principal's card (the runner's selector, the model's name, and the fallback's switch), a
// prompt's row, and the Global Duty Review's one card. Drawn to text, so no browser is needed.
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { golden } from "@/api/golden";
import { readFileSync } from "node:fs";
import type { Action, ActionResult, GlobalReviewSetting, HarnessModels, ModelSetting, Outcome, PromptSetting, SettingsView } from "@/api/types";
import { modelCardHref } from "@/lib/routes";
import { PROMPT_READS, THINKING_LEVEL, outcomeWords, thinkingLabel } from "@/lib/words";
import { APPLIES, RunnerCard, saveRunner, shortDetail } from "./RunnerCard";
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
    // Worded on the page, sent as the identifiers (each option's value).
    expect(options(html, "codex 思考强度")).toEqual([":执行器默认", "max:最高（已配置）*", "low:低", "xhigh:超高"]);
    expect(options(html, "agy 思考强度")).toEqual([":执行器默认", "off:关闭", "low:低", "medium:中*", "high:高", "xhigh:超高", "max:最高"]);
    // Native's level is the Worker slot's own, with no harness default to fall back to.
    expect(options(html, "NyPi 内置循环 思考强度")[0]).toBe("off:关闭");
    expect(options(html, "NyPi 内置循环 思考强度")).toContain("medium:中*");
  });

  it("falls back to the Principal's own level, named, where a harness has none", () => {
    const html = drawCard("principal", { codex: null }, { codex: null, agy: "low" });
    expect(options(html, "codex 思考强度")[0]).toBe(":与内置循环相同（高）*");
    expect(options(html, "agy 思考强度")).toContain("low:低*");
  });

  it("says when the chosen model's id fixes the level", () => {
    // The model id names the identifier, so the notice says it beside the word.
    expect(drawCard("principal", { codex: "model-c-xhigh" }, { codex: "low" })).toContain("模型 ID 已固定 超高（xhigh），此项暂不生效");
    expect(drawCard("principal", { codex: "model-c" }, { codex: "low" })).not.toContain("已固定");
  });

  it("has no plane-wide level below the rows", () => {
    const html = drawCard("worker", {}, {});
    expect(html).not.toContain("内置循环思考强度");
    expect(html.match(/思考强度<span/g)).toHaveLength(3);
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

// DESIGN-3: thinking levels in the page's words, sent as their identifiers (decision D219).
describe("a thinking level's words", () => {
  const LEVELS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"] as const;
  it("has a Chinese word for each of NyPi's seven levels, and shows any other as the harness names it", () => {
    expect(Object.keys(THINKING_LEVEL).sort()).toEqual([...LEVELS].sort());
    for (const level of LEVELS) {
      expect(thinkingLabel(level)).toBe(THINKING_LEVEL[level]);
      expect(thinkingLabel(level)).toMatch(/[\u4e00-\u9fff]/);
    }
    expect(new Set(LEVELS.map(thinkingLabel)).size).toBe(LEVELS.length);
    expect(thinkingLabel("ultra")).toBe("ultra");
    expect(thinkingLabel("toString")).toBe("toString");
    expect(outcomeWords({ code: "thinkingSaved", slot: "principal", level: "high" })).toBe("Principal 的思考强度改为 高");
  });

  it("keeps every option's value the identifier the actions send, in a slot's card and an executor's row", () => {
    const setting: ModelSetting = { slot: "observer", key: "observer.model", fallback: "work", appliesFrom: "task", thinkingKey: "observer.thinking", thinking: "xhigh" };
    const slot = renderToStaticMarkup(createElement(ModelSlot, { setting, catalog: view.catalog, levels: [...LEVELS], all: false, reload: () => {} }));
    for (const level of LEVELS) expect(slot).toContain(`<option value="${level}"${level === "xhigh" ? ' selected=""' : ""}>${THINKING_LEVEL[level]}</option>`);
    const runner = renderToStaticMarkup(createElement(RunnerCard, {
      role: "worker", setting: { slot: "work", key: "defaultModel", appliesFrom: "task", thinkingKey: "defaultThinking", thinking: "minimal" },
      config: { order: ["codex"], models: {}, thinking: { codex: "max" } },
      probe: { data: null, error: null, stale: false, loading: false, reload: () => {}, set: () => {} },
      catalog: view.catalog, levels: [...LEVELS], all: false, loading: false, harnesses: [], reload: () => {}, lit: false,
    }));
    for (const level of LEVELS) expect(runner).toContain(`<option value="${level}"`);
    expect(runner).toContain('<option value="max" selected="">最高</option>');
  });

  it("says whether a level is set on its own or inherited, on a slot's card and on each executor's row", () => {
    const own: ModelSetting = { slot: "observer", key: "observer.model", appliesFrom: "task", thinkingKey: "observer.thinking", thinking: "low" };
    const ownCard = renderToStaticMarkup(createElement(ModelSlot, { setting: own, catalog: view.catalog, levels: view.levels, all: false, reload: () => {} }));
    expect(ownCard).toContain("单独设定");
    expect(ownCard).not.toContain("默认继承");
    const inherited = renderToStaticMarkup(createElement(ModelSlot, { setting: { ...own, thinking: undefined }, catalog: view.catalog, levels: view.levels, all: false, reload: () => {} }));
    expect(inherited).toContain("默认继承");
    expect(inherited).not.toContain("单独设定");
    const rows = renderToStaticMarkup(createElement(RunnerCard, {
      role: "principal", setting: { slot: "principal", key: "principal.model", fallback: "work", appliesFrom: "activation", thinkingKey: "principal.thinking", thinking: "high" },
      config: { order: ["codex", "agy"], models: {}, thinking: { codex: "low", agy: null } },
      probe: { data: null, error: null, stale: false, loading: false, reload: () => {}, set: () => {} },
      catalog: view.catalog, levels: view.levels, all: false, loading: false, harnesses: [], reload: () => {}, lit: false,
    }));
    const row = (name: string) => rows.slice(rows.indexOf(`<strong class="text-sm">${name}</strong>`)).split("</li>")[0];
    expect(row("codex")).toContain("单独设定");
    expect(row("agy")).toContain("默认继承");
  });
});

// DESIGN-2: what an executor order bills, its saves, a harness turned off, and a long diagnostic.
describe("an executor card's boundaries and answers", () => {
  const drawOrder = (order: string[], extra: Partial<Parameters<typeof RunnerCard>[0]> = {}) => renderToStaticMarkup(createElement(RunnerCard, {
    role: "worker", setting: { slot: "work", key: "defaultModel", appliesFrom: "task" },
    config: { order, models: {}, thinking: {} },
    probe: { data: null, error: null, stale: false, loading: false, reload: () => {}, set: () => {} },
    catalog: view.catalog, levels: view.levels, all: false, loading: false, harnesses: [], reload: () => {}, lit: false, ...extra,
  }));

  it("says whether the order bills NyPi's direct API and its auxiliary services, or only the harnesses' accounts", () => {
    expect(drawOrder(["codex", "agy"])).toContain(">仅外部执行器</span>");
    expect(drawOrder(["codex", "native"])).toContain(">含内置直连与辅助 API</span>");
  });

  it("says why a harness turned off in the configuration cannot be added", () => {
    const html = drawOrder(["native"], {
      config: { order: ["native"], models: { codex: null, agy: null }, thinking: {} },
      harnesses: [{ name: "codex", binary: "codex", readiness: "disabled" }, { name: "agy", binary: "agy", readiness: "installed" }],
    });
    expect(html).toContain('<option value="codex" disabled="">codex（已在配置中停用）</option>');
    expect(html).toContain('<option value="agy">agy</option>');
  });

  it("cuts a long or many-lined diagnostic, with 展开 to read it whole, and leaves a short one whole", () => {
    expect(shortDetail("signed out")).toBeNull();
    const long = `error: ${"x".repeat(200)}`;
    expect(shortDetail(long)).toBe(`${long.slice(0, 140)}…`);
    expect(shortDetail("first line\nsecond line")).toBe("first line…");
    const html = drawOrder(["codex"], {
      probe: { data: { agents: { codex: { state: "unavailable", detail: long } } }, error: null, stale: false, loading: false, reload: () => {}, set: () => {} },
    });
    expect(html).toContain(`<p class="break-words [overflow-wrap:anywhere]" lang="en">${long.slice(0, 140)}…</p>`);
    expect(html).not.toContain(long);
    expect(html).toContain('aria-expanded="false">展开</button>');
  });

  it("says a taken save and from when it holds, and reads the order again after its own save or another page's", async () => {
    const run = async (result: ActionResult) => {
      const toasts: string[] = [];
      let reloads = 0;
      const sent: unknown[] = [];
      const ok = await saveRunner({ action: "setRunnerOrder", role: "worker", expectedOrder: ["codex"], order: ["agy"] }, "worker", () => (reloads += 1),
        async (action, opts) => {
          sent.push([action, opts]);
          return result;
        }, (_, text) => toasts.push(text));
      return { ok, toasts, reloads, sent };
    };
    const saved = await run({ ok: true, outcome: { code: "executorSaved" }, detail: "" });
    expect(saved).toMatchObject({ ok: true, toasts: [`已保存执行器设置 · ${APPLIES.worker}`], reloads: 1 });
    // Quiet: a refusal is the board's own toast (`act`), so it is never said twice.
    expect(saved.sent).toEqual([[{ action: "setRunnerOrder", role: "worker", expectedOrder: ["codex"], order: ["agy"] }, { quiet: true }]]);
    const overtaken = await run({ ok: false, outcome: { code: "runnerOrderChanged" }, detail: "" });
    expect(overtaken).toMatchObject({ ok: false, toasts: [], reloads: 1 });
    expect(outcomeWords({ code: "runnerOrderChanged" })).toContain("另一个页面已更改执行器顺序");
    const refused = await run({ ok: false, outcome: { code: "invalidRunnerOrder" }, detail: "" });
    expect(refused).toMatchObject({ ok: false, toasts: [], reloads: 0 });
  });
});

// DESIGN-3: what reads each prompt, in a short Chinese line where the page has one.
describe("a prompt's description in the page's words", () => {
  /** Every `reads` of the prompt book (nypi-core/src/prompt_book.rs), with Rust's line continuations
   * joined as the compiler joins them. */
  const book = readFileSync(new URL("../../../../nypi-core/src/prompt_book.rs", import.meta.url), "utf8");
  const reads = [...book.matchAll(/reads:\s*"((?:[^"\\]|\\[\s\S])*)"/g)].map((m) => m[1].replace(/\\\n\s*/g, "").replace(/\\"/g, '"'));

  it("has a line for every prompt the book describes, and none for a description it no longer has", () => {
    expect(reads.length).toBeGreaterThanOrEqual(50);
    for (const r of reads) expect(PROMPT_READS[r], r).toMatch(/[\u4e00-\u9fff]/);
    expect(Object.keys(PROMPT_READS).sort()).toEqual([...new Set(reads)].sort());
  });

  const row = (prompt: PromptSetting, open: boolean) => renderToStaticMarkup(createElement(Prompt, { prompt, open, onToggle: () => {}, reload: () => {}, onDirty: () => {} }));
  it("shows a known description in Chinese, keeping the English as the line's title", () => {
    const known: PromptSetting = { ...view.prompts[0], reads: reads[0] };
    const html = row(known, true);
    expect(html).toContain(`<p class="text-xs text-ink-3" title="${reads[0].replace(/'/g, "&#x27;")}">${PROMPT_READS[reads[0]]}</p>`);
    expect(row(known, false)).toContain(PROMPT_READS[reads[0]]);
  });
  it("shows an unknown description as it is, in English", () => {
    const unknown: PromptSetting = { ...view.prompts[0], reads: "Read by a part this page does not know yet." };
    expect(row(unknown, true)).toContain('<p class="text-xs text-ink-3" lang="en">Read by a part this page does not know yet.</p>');
  });
});
