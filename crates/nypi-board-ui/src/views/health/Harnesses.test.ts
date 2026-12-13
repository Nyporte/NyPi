//! Render the settings and economics wire data as a reader sees it, including an unchecked harness.
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { Economics } from "./Economics";
import { Harnesses } from "../settings/SettingsView";

it("shows each local harness's readiness and most recent check", () => {
  const html = renderToStaticMarkup(createElement(Harnesses, { harnesses: [
    { name: "codex", binary: "codex", readiness: "installed", check: { at: "2026-01-01", passed: true } },
    { name: "agy", binary: "agy", readiness: "installed", check: { at: "2026-01-02", passed: false, unavailable: "quota" } },
    { name: "absent", binary: "missing", readiness: "missing" },
    { name: "custom", binary: "custom", readiness: "disabled", check: { at: "2026-02-01", passed: false } },
  ] }));
  for (const text of ["额度已用尽", "最近检查通过", "2026-01-01", "最近检查失败", "尚未检查", "已停用", "找不到程序", "nypi acp check codex"])
    expect(html).toContain(text);
});

it("describes external runs alongside zero NyPi API spend", () => {
  const html = renderToStaticMarkup(createElement(Economics, { t: {
    daily: [], days: 1, byPlane: [], byService: [], byModel: [], tools: [], reliability: {
      retries: 0, retriesRecovered: 0, recoveryPct: null, compactions: 0, principalNudges: 0,
      reviews: 0, reviewRejections: 0, uncheckedChanges: 0, dropped: 0, guardianReviews: 0,
      guardianAutoApproved: 0, guardianEscalated: 0, fabricCalls: 0, fabricErrors: 0,
    }, externalRuns: 2,
  } }));
  for (const text of ["外部编码 Agent", "次运行", "API 费用估算", "订阅费用", "$0"]) expect(html).toContain(text);
});
