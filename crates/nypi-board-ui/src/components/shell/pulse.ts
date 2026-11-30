// What the Plane Pulse Strip says, derived once for the wide strip and the phone's compact one. It
// is worked out inside the store's selector and compared as text, so the strip draws again only
// when what it says changes, not with every snapshot or every word of a reply.
import { useMemo } from "react";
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
  const key = useBoard((s) => JSON.stringify(pulseOf(s.now, s.chatLive, s.principalLive)));
  return useMemo(() => JSON.parse(key) as Pulse, [key]);
}

function pulseOf(now: BoardNow, chatLive: PlaneLive | null, principalLive: PlaneLive | null): Pulse {
  const chat = now?.planes?.chat;
  const principal = now?.planes?.principal;
  const runs = now?.processes.filter((p) => p.task) ?? [];
  const today = now?.today;
  const chatBusy = isFlying(chatLive);
  const pBusy = isFlying(principalLive) || !!principal?.active;
  return {
    chat: { on: !!chat?.on, busy: chatBusy, step: chatBusy ? chatLive!.step : "Idle", model: shortModel(chat?.model) },
    principal: {
      on: !!principal?.on,
      busy: pBusy,
      step: isFlying(principalLive) ? principalLive!.step : principal?.active ? "Active" : "Idle",
      priority: principal?.active ? priorityCode(principal.active.priority) : null,
      suspended: principal?.suspended.length ?? 0,
      queued: principal?.queued.length ?? 0,
    },
    workers: {
      active: runs.filter((p) => p.step.kind !== "idle").length,
      retrying: runs.filter((p) => p.step.kind === "retrying").length,
      waiting: runs.filter((p) => p.step.kind === "approval").length,
    },
    needs: now?.inbox.length ?? 0,
    today: {
      cost: cost(today?.cost ?? 0),
      cache: pct(today?.cacheHitPct ?? null),
      errors: today?.errors ?? 0,
      lowCache: today?.cacheHitPct != null && today.cacheHitPct < 50,
    },
  };
}
