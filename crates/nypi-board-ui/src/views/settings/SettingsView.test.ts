// The Planning card as it is drawn: the runner's selector, the model's name, and the fallback's
// switch. Drawn to text, so no browser is needed.
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { golden } from "@/api/golden";
import type { PrincipalSetting, SettingsView } from "@/api/types";
import { ModelSlot } from "./SettingsView";
import { AutonomySection, validateAutopilot, validateDmn, validateGoals } from "./Autonomy";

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

describe("the Autonomy settings section", () => {
  it("renders DMN, GoalReview, and Autopilot cards with labels and injects no inline style", () => {
    const html = renderToStaticMarkup(
      createElement(AutonomySection, {
        dmn: view.dmn,
        goals: view.goals,
        autopilot: view.autopilot,
        reload: () => {},
        onDirty: () => {},
      }),
    );
    expect(html).toContain("Autopilot 连续自主推进");
    expect(html).toContain("DMN 空闲巡视");
    expect(html).toContain("GoalReview 定时目标巡检");
    expect(html).toContain("autopilot.cooldownSecs");
    expect(html).toContain("dmn.idleMinutes");
    expect(html).toContain("goals.reviewEveryHours");
    expect(html).not.toContain("style=");
  });

  it("validates DMN, GoalReview, and Autopilot bounds cleanly", () => {
    expect(validateDmn(view.dmn)).toBeNull();
    expect(validateDmn({ ...view.dmn, idleMinutes: 0 })).not.toBeNull();
    expect(validateDmn({ ...view.dmn, maxTokensPerDay: 100 })).not.toBeNull();

    expect(validateGoals(view.goals)).toBeNull();
    expect(validateGoals({ ...view.goals, reviewEveryHours: -1 })).not.toBeNull();
    expect(validateGoals({ ...view.goals, maxReviewsPerDay: 0 })).not.toBeNull();

    expect(validateAutopilot(view.autopilot)).toBeNull();
    expect(validateAutopilot({ ...view.autopilot, cooldownSecs: 2 })).not.toBeNull();
    expect(validateAutopilot({ ...view.autopilot, maxConsecutiveNoops: 0 })).not.toBeNull();
  });
});
