// The Planning card as it is drawn: the runner's selector, the model's name, and the fallback's
// switch. Drawn to text, so no browser is needed.
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { golden } from "@/api/golden";
import type { PrincipalSetting, SettingsView } from "@/api/types";
import { ModelSlot } from "./SettingsView";

const view: SettingsView = golden.SettingsView[0];
const draw = (key: string, principal?: PrincipalSetting) =>
  renderToStaticMarkup(
    createElement(ModelSlot, { setting: view.models.find((m) => m.key === key)!, catalog: view.catalog, levels: view.levels, all: false, reload: () => {}, principal }),
  );

describe("the Planning card", () => {
  it("offers the runners, names the fallback model, and lets the fallback be turned off", () => {
    const html = draw("principal.model", view.principal);
    expect(html).toContain("运行方");
    expect(html).toContain('<option value="auto" selected="">与任务相同（other）· 无法运行</option>');
    expect(html).toContain('<option value="other" disabled="">');
    expect(html).toContain('<option value="agy">agy</option>');
    expect(html).toContain("备用模型");
    expect(html).toMatch(/<input type="checkbox"[^>]*checked=""/);
    expect(html).toContain("is turned off");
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
