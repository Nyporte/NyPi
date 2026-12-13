// The fleet Overview (`/health`, decision D167) as drawn from the home screen and its two reads:
// today's API cost leads to Economics and says when only the auxiliary services spent it, the hub's
// executor orders lead to their Settings cards, an unbound WeChat says how to bind it, a blocked
// task is cancelled only on a second press with the exact record drawn, and 刷新 reads both sources
// again. Drawn to text, so no browser is needed.
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { StaticRouter } from "react-router-dom/server";
import { describe, expect, it } from "vitest";
import { golden } from "@/api/golden";
import type { Now, Overview, SchedulesView, TaskNode } from "@/api/types";
import { twoStepPress } from "@/components/ui";
import type { Loaded } from "@/lib/useApi";
import { modelCardHref } from "@/lib/routes";
import { apiSpendWords, cancelBlockedAction, Fleet, refreshFleet } from "./Devices";

const loaded = <T,>(data: T | null, over: Partial<Loaded<T>> = {}): Loaded<T> => ({ data, error: null, loading: false, stale: false, reload: () => {}, set: () => {}, ...over });
const overview: Overview = golden.Overview[0];
const blocked: TaskNode = { id: "t-blocked", goal: "Wait for the vendor", state: "blocked", depth: 0, place: { device: null, folder: "/work" }, blockedSince: "2026-12-10T09:00:00Z" };
const now = (): Now => {
  const base = structuredClone(golden.Now[0]) as Now;
  return { ...base, graph: [...base.graph, blocked] };
};
const draw = (o: Overview | null, over: { overview?: Partial<Loaded<Overview>>; schedules?: Partial<Loaded<SchedulesView>> } = {}) =>
  renderToStaticMarkup(createElement(StaticRouter, { location: "/health" }, createElement(Fleet, { now: now(), overview: loaded(o, over.overview), schedules: loaded<SchedulesView>({ schedules: [] } as unknown as SchedulesView, over.schedules) })));

describe("today's API cost", () => {
  it("names the planes that made metered calls", () => {
    expect(apiSpendWords({ apiCostToday: 0.12, apiPlanesToday: ["chat", "principal"] })).toBe("今日有 API 调用的平面 · Chat、Principal");
  });
  it("says the auxiliary services spent it when no plane made a call, and 暂无记录 only when nothing was spent", () => {
    expect(apiSpendWords({ apiCostToday: 0.04, apiPlanesToday: [] })).toBe("含辅助服务（反思/画像/观察者/守卫/压缩）");
    expect(apiSpendWords({ apiCostToday: 0, apiPlanesToday: [] })).toBe("今日有 API 调用的平面 · 暂无记录");
    const html = draw({ ...overview, apiCostToday: 0.04, apiPlanesToday: [] });
    expect(html).toContain("含辅助服务（反思/画像/观察者/守卫/压缩）");
    expect(html).not.toContain("暂无记录");
  });
  it("leads to Economics", () => {
    expect(draw(overview)).toMatch(/<a [^>]*href="\/health\?tab=economics"[^>]*>[^]*今日 API 费用估算/);
  });
});

describe("the hub's executor orders", () => {
  it("lead to the Principal's and the Worker's cards in Settings", () => {
    const html = draw(overview);
    expect(modelCardHref("principal")).toBe("/settings#model-principal");
    expect(html).toMatch(/<a [^>]*href="\/settings#model-principal"[^>]*>Principal 执行顺序/);
    expect(html).toMatch(/<a [^>]*href="\/settings#model-work"[^>]*>Worker 执行顺序/);
  });
});

describe("WeChat ClawBot", () => {
  it("says how to bind it while it is not bound, and nothing of it once it is", () => {
    expect(draw({ ...overview, wechatBound: false })).toContain("nypi wechat-login");
    expect(draw(overview)).not.toContain("nypi wechat-login");
  });
});

describe("a blocked task's cancel", () => {
  it("is a two-step button: the first press arms it, only the second confirms", () => {
    const first = twoStepPress(false);
    expect(first).toEqual({ armed: true, confirm: false });
    const second = twoStepPress(first.armed);
    expect(second).toEqual({ armed: false, confirm: true });
    const html = draw(overview);
    // Drawn unarmed, as the two-step button's danger variant, never a plain link-like button.
    expect(html).toMatch(/<button[^>]*class="[^"]*btn-danger[^"]*"[^>]*>.*?取消任务<\/button>/);
    expect(html).not.toContain("确认取消？");
  });
  it("sends the exact record drawn: its id and since when it is blocked", () => {
    expect(cancelBlockedAction({ ...blocked, blockedSince: blocked.blockedSince! })).toEqual({ action: "cancelBlocked", task: "t-blocked", since: "2026-12-10T09:00:00Z" });
  });
});

describe("刷新", () => {
  it("reads both the overview and the schedules again", () => {
    const read: string[] = [];
    refreshFleet({ reload: () => read.push("overview") }, { reload: () => read.push("schedules") });
    expect(read).toEqual(["overview", "schedules"]);
  });
  it("is offered, and held while a read is on its way", () => {
    expect(draw(overview)).toMatch(/<button[^>]*>.*?刷新<\/button>/);
    const busy = draw(overview, { schedules: { loading: true } });
    expect(busy).toMatch(/<button[^>]*disabled=""[^>]*>.*?刷新中<\/button>/);
  });
});
