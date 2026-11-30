// Measuring the page while it is developed (never in a production build): every React commit's
// time, and the store, for driving the page through a busy moment and reading what it costs.
import type { ProfilerOnRenderCallback } from "react";
import { useBoard } from "@/store";

type Commit = { id: string; phase: string; ms: number; at: number };

declare global {
  interface Window {
    __board?: typeof useBoard;
    __commits?: Commit[];
  }
}

export const recordCommit: ProfilerOnRenderCallback = (id, phase, actualDuration, _base, _start, commitTime) => {
  const commits = (window.__commits ??= []);
  commits.push({ id, phase, ms: actualDuration, at: commitTime });
  if (commits.length > 5000) commits.splice(0, 1000);
};

export function exposeStore(): void {
  window.__board = useBoard;
}
