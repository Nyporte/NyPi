// What the top bar says, derived once for the wide strip and the phone's compact one. It speaks only
// when there is something to see: the Principal while it works or holds work back, the Workers while
// they run, and what waits for the user (the board's inbox, less what the page knows is settled
// already: `openCount`). Idle planes and the day's spend are not here (the spend is
// on Health). The store's selector reads it as a flat row of words and numbers, compared item by
// item (`useShallow`), so the bar draws again only when what it says changes, not with every
// snapshot or every word of a reply, and nothing is serialized to find that out.
import { useMemo } from "react";
import { useShallow } from "zustand/react/shallow";
import { flightStepWords } from "@/lib/derive";
import { isFlying } from "@/lib/flight";
import { priorityCode } from "@/lib/format";
import { openCount } from "@/lib/needs";
import type { Now, PlaneLive } from "@/api/types";
import { useBoard } from "@/store";

type BoardNow = Now | null;

export interface Pulse {
  principal: {
    /** Working, holding suspended work, or with work queued: worth a capsule. */
    shown: boolean;
    busy: boolean;
    step: string;
    priority: string | null;
    suspended: number;
    queued: number;
  };
  workers: { shown: boolean; active: number; retrying: number };
  needs: number;
  /** The Principal or a Worker is running: what Live Flight would show. */
  running: boolean;
}

export function usePulse(): Pulse {
  const flat = useBoard(useShallow((s) => flatPulse(s.now, s.principalLive, s.settledNeeds)));
  return useMemo(() => nest(flat), [flat]);
}

/** How many things wait on the user: the one number behind every badge of it. */
export function useNeeds(): number {
  return useBoard((s) => openCount(s.now?.inbox, s.settledNeeds));
}

/** The pulse a snapshot and the Principal's flight give: pure, so it is tested without a store.
 * `settled`: the inbox keys the page knows are settled already. */
export function pulseOf(now: BoardNow, principalLive: PlaneLive | null, settled: ReadonlySet<string> = NOTHING_SETTLED): Pulse {
  return nest(flatPulse(now, principalLive, settled));
}

const NOTHING_SETTLED: ReadonlySet<string> = new Set();

/** The pulse as one level of words and numbers: what `useShallow` can compare. */
interface Flat {
  pBusy: boolean;
  pStep: string;
  pPriority: string | null;
  pSuspended: number;
  pQueued: number;
  active: number;
  retrying: number;
  needs: number;
}

function flatPulse(now: BoardNow, principalLive: PlaneLive | null, settled: ReadonlySet<string>): Flat {
  const principal = now?.planes?.principal;
  let active = 0;
  let retrying = 0;
  for (const p of now?.processes ?? []) {
    if (!p.task || p.step.kind === "idle") continue;
    active += 1;
    if (p.step.kind === "retrying") retrying += 1;
  }
  const flying = isFlying(principalLive);
  return {
    pBusy: flying || !!principal?.active,
    pStep: flying ? flightStepWords(principalLive!.step) : principal?.active ? "进行中" : "",
    pPriority: principal?.active ? priorityCode(principal.active.priority) : null,
    pSuspended: principal?.suspended.length ?? 0,
    pQueued: principal?.queued.length ?? 0,
    active,
    retrying,
    needs: openCount(now?.inbox, settled),
  };
}

function nest(f: Flat): Pulse {
  return {
    principal: {
      shown: f.pBusy || f.pSuspended > 0 || f.pQueued > 0,
      busy: f.pBusy,
      step: f.pStep,
      priority: f.pPriority,
      suspended: f.pSuspended,
      queued: f.pQueued,
    },
    workers: { shown: f.active > 0 || f.retrying > 0, active: f.active, retrying: f.retrying },
    needs: f.needs,
    running: f.pBusy || f.active > 0,
  };
}
