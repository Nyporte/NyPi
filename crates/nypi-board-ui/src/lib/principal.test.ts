// The Planning card says what its model is for under each runner, as the board's fixture sends it.
import { describe, expect, it } from "vitest";
import { golden } from "@/api/golden";
import type { PrincipalSetting } from "@/api/types";
import { planningWords, runnerLabel } from "./principal";

const agy: PrincipalSetting = { runner: "agy", choices: [], agent: "agy", fallbackToNative: true, nativeModel: "a/plan" };

describe("who runs the Principal", () => {
  it("calls the Planning model the fallback while an agent runs", () => {
    const words = planningWords(agy);
    expect(words).toMatchObject({ now: "agy", modelLabel: "Fallback model", problem: null });
    expect(words.runs).toContain("agy runs every planning step");
    expect(words.runs).toContain("takes over on the fallback model (a/plan)");
    expect(planningWords({ ...agy, nativeModel: undefined }).runs).toContain("(the Work model)");
    expect(planningWords({ ...agy, agentModel: "theirs" }).now).toBe("agy/theirs");
  });
  it("says that the model plans nothing with the fallback off", () => {
    const words = planningWords({ ...agy, fallbackToNative: false });
    expect(words.modelLabel).toContain("off");
    expect(words.runs).toContain("fails and you are told");
    expect(words.runs).not.toContain("takes over");
  });
  it("calls it the model while NyPi's own loop runs", () => {
    const words = planningWords({ ...agy, runner: "native", agent: undefined });
    expect(words).toMatchObject({ now: "a/plan", modelLabel: "Model", problem: null });
    expect(words.runs).toContain("directly on this model");
  });
  it("reads the board's own examples", () => {
    const [auto, native] = golden.SettingsView.map((view): PrincipalSetting => view.principal);
    expect(auto.choices.map(runnerLabel)).toEqual(["agy", "other · cannot run", "NyPi's own loop", "Same as tasks (other) · cannot run"]);
    expect(planningWords(auto).problem).toBe("The coding agent other is turned off. Until that changes, planning runs on the fallback model.");
    expect(planningWords({ ...auto, fallbackToNative: false }).problem).toContain("every planning step fails");
    expect(planningWords(native)).toMatchObject({ now: "the Work model", modelLabel: "Model" });
    expect(runnerLabel({ runner: "auto", available: true })).toBe("Same as tasks (NyPi's own loop)");
  });
});
