// What the Principal's card of the Settings page says of who runs it (decision D137): the runners
// it offers, what the model below is for under each, and what happens when a coding agent fails.
// What an agent's name comes to, and whether it may run, is the board's to say as facts; the
// words are the page's (decision D148).
import type { PrincipalSetting, RunnerChoice } from "@/api/types";
import { RUNNER_PROBLEM, SLOT } from "./words";

const OWN = "NyPi 内置循环";

export function runnerLabel(choice: RunnerChoice): string {
  const off = choice.available ? "" : " · 无法运行";
  if (choice.runner === "native") return OWN;
  if (choice.runner === "auto") return `与任务相同（${choice.agent ?? OWN}）${off.trimStart()}`;
  return `${choice.runner}${off}`;
}

export interface PrincipalWords {
  /** What runs an activation now, in a few words. */
  now: string;
  /** What the card's model selector is called. */
  modelLabel: string;
  /** Who runs each activation, and what the model below is for. */
  runs: string;
  /** What is wrong, with what happens because of it. */
  problem: string | null;
}

export function principalWords(p: PrincipalSetting): PrincipalWords {
  const own = p.nativeModel ?? `${SLOT.work.title} 的模型`;
  if (!p.agent) {
    return { now: own, modelLabel: "模型", runs: `Principal 的每次激活都由 ${OWN}直接在此模型上运行。`, problem: null };
  }
  const now = p.agentModel ? `${p.agent}/${p.agentModel}` : p.agent;
  const theirs = p.agentModel ? `它自己的模型 ${p.agentModel}` : "它自选的模型";
  const first = `Principal 的每次激活都由编码 Agent ${p.agent} 运行，使用${theirs}。`;
  const wrong = p.problem ? RUNNER_PROBLEM[p.problem](p.agent) : null;
  return p.fallbackToNative
    ? {
        now,
        modelLabel: "备用模型",
        runs: `${first}它无法启动或失败时，由 ${OWN}在备用模型（${own}）上接手，稍后再重试 ${p.agent}。`,
        problem: wrong ? `${wrong}在此之前，Principal 在备用模型上运行。` : null,
      }
    : {
        now,
        modelLabel: "备用模型（已关闭）",
        runs: `${first}它失败时，这次激活即失败并通知你：下方模型不参与。`,
        problem: wrong ? `${wrong}备用已关闭，每次激活都会失败。` : null,
      };
}
