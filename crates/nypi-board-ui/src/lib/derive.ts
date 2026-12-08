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

/** A step in a few words: 思考中, 撰写中, 运行 bash, 重试 2/3, 等你允许 bash. */
export function stepWords(step: Step): string {
  switch (step.kind) {
    case "idle":
      return "空闲";
    case "waiting":
      return "等待模型";
    case "thinking":
      return "思考中";
    case "writing":
      return "撰写中";
    case "tool":
      return `运行 ${step.name}`;
    case "retrying":
      return `重试 ${step.attempt}/${step.maxAttempts}`;
    case "compacting":
      return "压缩 Context";
    case "approval":
      return `等你允许 ${step.tool}`;
  }
}

/** A flight's `step` as shown. The hub writes it in English (nypi-core's flight.rs: Thinking,
 * Writing, Reading x, Calling x) and the page keeps those words as values it compares; only what
 * is shown is put in Chinese, and a step it does not know is shown as it came. */
export function flightStepWords(step: string): string {
  const known: Record<string, string> = { Thinking: "思考中", Writing: "撰写中", Done: "已完成", Idle: "空闲", idle: "空闲", Active: "进行中" };
  if (known[step]) return known[step];
  const tool = /^(Reading|Calling|Running) (.+)$/.exec(step);
  if (tool) return `${tool[1] === "Reading" ? "读取" : tool[1] === "Calling" ? "调用" : "运行"} ${tool[2]}`;
  return step;
}

export function stepSince(step: Step): string | null {
  return step.kind === "idle" ? null : step.since;
}

/** The conversation's own process, while it answers: what Stop in the composer stops. */
export function chatProcess(now: Now | null): Process | null {
  return now?.processes.find((p) => !p.task && (p.frontEnd === "hub" || p.frontEnd === "daemon") && p.runStarted) ?? null;
}
