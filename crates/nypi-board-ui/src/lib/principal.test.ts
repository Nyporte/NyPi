// The Planning card says what its model is for under each runner, as the board's fixture sends it.
import { describe, expect, it } from "vitest";
import { golden } from "@/api/golden";
import type { PrincipalSetting } from "@/api/types";
import { planningWords, runnerLabel } from "./principal";

const agy: PrincipalSetting = { runner: "agy", choices: [], agent: "agy", fallbackToNative: true, nativeModel: "a/plan" };

describe("who runs the Principal", () => {
  it("calls the Planning model the fallback while an agent runs", () => {
    const words = planningWords(agy);
    expect(words).toMatchObject({ now: "agy", modelLabel: "备用模型", problem: null });
    expect(words.runs).toContain("由编码 Agent agy 运行");
    expect(words.runs).toContain("在备用模型（a/plan）上接手");
    expect(planningWords({ ...agy, nativeModel: undefined }).runs).toContain("（工作模型）");
    expect(planningWords({ ...agy, agentModel: "theirs" }).now).toBe("agy/theirs");
  });
  it("says that the model plans nothing with the fallback off", () => {
    const words = planningWords({ ...agy, fallbackToNative: false });
    expect(words.modelLabel).toContain("已关闭");
    expect(words.runs).toContain("即失败并通知你");
    expect(words.runs).not.toContain("接手");
  });
  it("calls it the model while NyPi's own loop runs", () => {
    const words = planningWords({ ...agy, runner: "native", agent: undefined });
    expect(words).toMatchObject({ now: "a/plan", modelLabel: "模型", problem: null });
    expect(words.runs).toContain("直接在此模型上运行");
  });
  it("reads the board's own examples", () => {
    const [auto, native] = golden.SettingsView.map((view): PrincipalSetting => view.principal);
    expect(auto.choices.map(runnerLabel)).toEqual(["agy", "other · 无法运行", "NyPi 内置循环", "与任务相同（other）· 无法运行"]);
    expect(planningWords(auto).problem).toBe("The coding agent other is turned off. 在此之前，规划将在备用模型上运行。");
    expect(planningWords({ ...auto, fallbackToNative: false }).problem).toContain("每个规划步骤都会失败");
    expect(planningWords(native)).toMatchObject({ now: "工作模型", modelLabel: "模型" });
    expect(runnerLabel({ runner: "auto", available: true })).toBe("与任务相同（NyPi 内置循环）");
  });
});
