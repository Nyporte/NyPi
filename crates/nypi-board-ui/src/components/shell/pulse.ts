// What the Plane Pulse Strip says, derived once for the wide strip and the phone's compact one. The
// store's selector reads it as a flat row of words and numbers, compared item by item
// (`useShallow`), so the strip draws again only when what it says changes, not with every snapshot
// or every word of a reply, and nothing is serialized to find that out.
import { useMemo } from "react";
import { useShallow } from "zustand/react/shallow";
import { flightStepWords } from "@/lib/derive";
import { isFlying } from "@/lib/flight";
import { cost, pct, priorityCode, shortModel } from "@/lib/format";
import type { Now, PlaneLive } from "@/api/types";
import { useBoard } from "@/store";

type BoardNow = Now | null;

export interface Pulse {
  chat: { on: boolean; busy: boolean; step: string; model: string };
  principal: { on: boolean; busy: boolean; step: string; priority: string | null; suspended: number; queued: number };
  workers: { active: number; retrying: number; waiting: number };
  needs: number;
  today: { cost: string; cache: string; errors: number; lowCache: boolean };
}

export function usePulse(): Pulse {
  const flat = useBoard(useShallow((s) => flatPulse(s.now, s.chatLive, s.principalLive)));
  return useMemo(() => nest(flat), [flat]);
}

/** The pulse as one level of words and numbers: what `useShallow` can compare. */
interface Flat {
  chatOn: boolean;
  chatBusy: boolean;
  chatStep: string;
  chatModel: string;
  pOn: boolean;
  pBusy: boolean;
  pStep: string;
  pPriority: string | null;
  pSuspended: number;
  pQueued: number;
  active: number;
  retrying: number;
  waiting: number;
  needs: number;
  cost: string;
  cache: string;
  errors: number;
  lowCache: boolean;
}

function flatPulse(now: BoardNow, chatLive: PlaneLive | null, principalLive: PlaneLive | null): Flat {
  const chat = now?.planes?.chat;
  const principal = now?.planes?.principal;
  const today = now?.today;
  const chatBusy = isFlying(chatLive);
  let active = 0;
  let retrying = 0;
  let waiting = 0;
  for (const p of now?.processes ?? []) {
    if (!p.task || p.step.kind === "idle") continue;
    active += 1;
    if (p.step.kind === "retrying") retrying += 1;
    if (p.step.kind === "approval") waiting += 1;
  }
  return {
    chatOn: !!chat?.on,
    chatBusy,
    chatStep: chatBusy ? flightStepWords(chatLive!.step) : "空闲",
    chatModel: shortModel(chat?.model),
    pOn: !!principal?.on,
    pBusy: isFlying(principalLive) || !!principal?.active,
    pStep: isFlying(principalLive) ? flightStepWords(principalLive!.step) : principal?.active ? "进行中" : "空闲",
    pPriority: principal?.active ? priorityCode(principal.active.priority) : null,
    pSuspended: principal?.suspended.length ?? 0,
    pQueued: principal?.queued.length ?? 0,
    active,
    retrying,
    waiting,
    needs: now?.inbox.length ?? 0,
    cost: cost(today?.cost ?? 0),
    cache: pct(today?.cacheHitPct ?? null),
    errors: today?.errors ?? 0,
    lowCache: today?.cacheHitPct != null && today.cacheHitPct < 50,
  };
}

function nest(f: Flat): Pulse {
  return {
    chat: { on: f.chatOn, busy: f.chatBusy, step: f.chatStep, model: f.chatModel },
    principal: { on: f.pOn, busy: f.pBusy, step: f.pStep, priority: f.pPriority, suspended: f.pSuspended, queued: f.pQueued },
    workers: { active: f.active, retrying: f.retrying, waiting: f.waiting },
    needs: f.needs,
    today: { cost: f.cost, cache: f.cache, errors: f.errors, lowCache: f.lowCache },
  };
}
