// The Principal's card says what its model is for under each runner, as the board's fixture sends it.
import { describe, expect, it } from "vitest";
import { golden } from "@/api/golden";
import type { PrincipalSetting } from "@/api/types";
import { principalWords, runnerLabel } from "./principal";

const agy: PrincipalSetting = { runner: "agy", choices: [], agent: "agy", fallbackToNative: true, nativeModel: "a/plan" };

describe("who runs the Principal", () => {
  it("calls the card's model the fallback while an agent runs", () => {
    const words = principalWords(agy);
    expect(words).toMatchObject({ now: "agy", modelLabel: "备用模型", problem: null });
    expect(words.runs).toContain("由编码 Agent agy 运行");
    expect(words.runs).toContain("在备用模型（a/plan）上接手");
    expect(principalWords({ ...agy, nativeModel: undefined }).runs).toContain("（Worker 的模型）");
    expect(principalWords({ ...agy, agentModel: "theirs" }).now).toBe("agy/theirs");
  });
  it("says that the model takes no part with the fallback off", () => {
    const words = principalWords({ ...agy, fallbackToNative: false });
    expect(words.modelLabel).toContain("已关闭");
    expect(words.runs).toContain("即失败并通知你");
    expect(words.runs).not.toContain("接手");
  });
  it("calls it the model while NyPi's own loop runs", () => {
    const words = principalWords({ ...agy, runner: "native", agent: undefined });
    expect(words).toMatchObject({ now: "a/plan", modelLabel: "模型", problem: null });
    expect(words.runs).toContain("直接在此模型上运行");
  });
  it("reads the board's own examples", () => {
    const [auto, native] = golden.SettingsView.map((view): PrincipalSetting => view.principal);
    expect(auto.choices.map(runnerLabel)).toEqual(["agy", "other · 无法运行", "NyPi 内置循环", "与任务相同（other）· 无法运行"]);
    expect(principalWords(native)).toMatchObject({ now: "Worker 的模型", modelLabel: "模型" });
    expect(runnerLabel({ runner: "auto", available: true })).toBe("与任务相同（NyPi 内置循环）");
  });
  it("words what is wrong from the fact the board sends, with what comes of it", () => {
    const [auto] = golden.SettingsView.map((view): PrincipalSetting => view.principal);
    expect(principalWords(auto).problem).toBe("编码 Agent other 已关闭。在此之前，Principal 在备用模型上运行。");
    expect(principalWords({ ...auto, fallbackToNative: false }).problem).toBe("编码 Agent other 已关闭。备用已关闭，每次激活都会失败。");
    expect(principalWords({ ...auto, problem: "notSetUp" }).problem).toContain("尚未配置名为 other 的编码 Agent（tasks.acpAgents）。");
    // The card says one plane's name, and never an English sentence inside a Chinese one.
    for (const problem of golden.RunnerProblem) {
      const said = principalWords({ ...auto, problem });
      expect(said.problem).not.toMatch(/turned off|is set up|规划/);
      expect(said.runs).not.toContain("规划");
    }
  });
});
