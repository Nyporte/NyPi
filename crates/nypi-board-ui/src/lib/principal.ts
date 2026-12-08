// What the Planning card of the Settings page says of who runs the Principal (decision D137): the
// runners it offers, what the Planning model is for under each, and what happens when a coding
// agent fails. What an agent's name comes to, and whether it may run, is the board's to say.
import type { PrincipalSetting, RunnerChoice } from "@/api/types";

const OWN = "NyPi 内置循环";

export function runnerLabel(choice: RunnerChoice): string {
  const off = choice.available ? "" : " · 无法运行";
  if (choice.runner === "native") return OWN;
  if (choice.runner === "auto") return `与任务相同（${choice.agent ?? OWN}）${off.trimStart()}`;
  return `${choice.runner}${off}`;
}

export interface PlanningWords {
  /** What runs a planning step now, in a few words. */
  now: string;
  /** What the Planning model's selector is called. */
  modelLabel: string;
  /** Who runs each planning step, and what the model below is for. */
  runs: string;
  /** What is wrong, with what happens because of it. */
  problem: string | null;
}

export function planningWords(p: PrincipalSetting): PlanningWords {
  const own = p.nativeModel ?? "工作模型";
  if (!p.agent) {
    return { now: own, modelLabel: "模型", runs: "每个规划步骤都由 NyPi 内置循环直接在此模型上运行。", problem: null };
  }
  const now = p.agentModel ? `${p.agent}/${p.agentModel}` : p.agent;
  const theirs = p.agentModel ? `它自己的模型 ${p.agentModel}` : "它自选的模型";
  const first = `每个规划步骤都由编码 Agent ${p.agent} 运行，使用${theirs}。`;
  return p.fallbackToNative
    ? {
        now,
        modelLabel: "备用模型",
        runs: `${first}它无法启动或失败时，由 NyPi 内置循环在备用模型（${own}）上接手，稍后再重试 ${p.agent}。`,
        problem: p.problem ? `${p.problem} 在此之前，规划将在备用模型上运行。` : null,
      }
    : {
        now,
        modelLabel: "备用模型（已关闭）",
        runs: `${first}它失败时，该规划步骤即失败并通知你：下方模型不参与规划。`,
        problem: p.problem ? `${p.problem} 备用已关闭，每个规划步骤都会失败。` : null,
      };
}
