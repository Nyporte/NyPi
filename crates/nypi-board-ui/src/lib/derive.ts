// What several views read off the store the same way: the running workers with their flights, and
// what a process's step says in words.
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

/** A step in a few words: Thinking, Writing, Running bash, Retrying 2/3, Waiting for you. */
export function stepWords(step: Step): string {
  switch (step.kind) {
    case "idle":
      return "Idle";
    case "waiting":
      return "Waiting for the model";
    case "thinking":
      return "Thinking";
    case "writing":
      return "Writing";
    case "tool":
      return `Running ${step.name}`;
    case "retrying":
      return `Retrying ${step.attempt}/${step.maxAttempts}`;
    case "compacting":
      return "Compacting context";
    case "approval":
      return `Waiting for you to allow ${step.tool}`;
  }
}

export function stepSince(step: Step): string | null {
  return step.kind === "idle" ? null : step.since;
}

/** The conversation's own process, while it answers: what Stop in the composer stops. */
export function chatProcess(now: Now | null): Process | null {
  return now?.processes.find((p) => !p.task && (p.frontEnd === "hub" || p.frontEnd === "daemon") && p.runStarted) ?? null;
}
