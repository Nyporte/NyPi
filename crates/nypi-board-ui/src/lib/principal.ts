// What the Planning card of the Settings page says of who runs the Principal (decision D137): the
// runners it offers, what the Planning model is for under each, and what happens when a coding
// agent fails. What an agent's name comes to, and whether it may run, is the board's to say.
import type { PrincipalSetting, RunnerChoice } from "@/api/types";

const OWN = "NyPi's own loop";

export function runnerLabel(choice: RunnerChoice): string {
  const off = choice.available ? "" : " · cannot run";
  if (choice.runner === "native") return OWN;
  if (choice.runner === "auto") return `Same as tasks (${choice.agent ?? OWN})${off}`;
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
  const own = p.nativeModel ?? "the Work model";
  if (!p.agent) {
    return { now: own, modelLabel: "Model", runs: "NyPi's own loop runs every planning step, directly on this model.", problem: null };
  }
  const now = p.agentModel ? `${p.agent}/${p.agentModel}` : p.agent;
  const theirs = p.agentModel ? `its own model ${p.agentModel}` : "the model it chooses itself";
  const first = `The coding agent ${p.agent} runs every planning step, on ${theirs}.`;
  return p.fallbackToNative
    ? {
        now,
        modelLabel: "Fallback model",
        runs: `${first} When it cannot start or fails, NyPi's own loop takes over on the fallback model (${own}), and ${p.agent} is tried again later.`,
        problem: p.problem ? `${p.problem} Until that changes, planning runs on the fallback model.` : null,
      }
    : {
        now,
        modelLabel: "Fallback model (off)",
        runs: `${first} When it fails, the planning step fails and you are told: the model below plans nothing.`,
        problem: p.problem ? `${p.problem} With the fallback off, every planning step fails.` : null,
      };
}
