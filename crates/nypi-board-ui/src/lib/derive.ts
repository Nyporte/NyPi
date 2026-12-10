// What several views read off the store the same way: the running workers with their flights, and
// since when a step has been going. What a step says in words is lib/words.ts.
import type { Now, PlaneLive, Process, Step } from "@/api/types";

export interface WorkerRun {
  process: Process;
  flight: PlaneLive | null;
}

/** The processes working on a task now, with what they are writing, the newest first. A process
 * that holds a task but is idle is not working (the pulse strip counts it out the same way). */
export function workerRuns(now: Now | null, flights: Record<string, PlaneLive>): WorkerRun[] {
  if (!now) return [];
  return now.processes
    .filter((p) => p.task && p.step.kind !== "idle")
    .map((process) => ({ process, flight: flights[process.id] ?? null }))
    .sort((a, b) => (b.process.runStarted ?? "").localeCompare(a.process.runStarted ?? ""));
}

export function stepSince(step: Step): string | null {
  return step.kind === "idle" ? null : step.since;
}

/** The conversation's own process, while it answers: what Stop in the composer stops. */
export function chatProcess(now: Now | null): Process | null {
  return now?.processes.find((p) => !p.task && (p.frontEnd === "hub" || p.frontEnd === "daemon") && p.runStarted) ?? null;
}
