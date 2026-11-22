// Live (`/`): the conversation with Lucia, centred and quiet, with what needs the user just above
// the box to talk to her. It follows new words while the reader is at the bottom (within 60px)
// until they scroll up; then a pill leads back. `?turn=`, `?approval=`, `?join=` focus their item.
import clsx from "clsx";
import { AnimatePresence, motion } from "framer-motion";
import { ArrowDown, ArrowUpRight } from "lucide-react";
import { Fragment, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Link, useSearchParams } from "react-router-dom";
import type { TraceList, TraceSummary } from "@/api/types";
import { isFlying } from "@/lib/flight";
import { dayLabel, priorityCode } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { useBoard } from "@/store";
import { NeedsYou } from "@/components/needs/NeedsYou";
import { Skeleton, Spinner } from "@/components/ui";
import { Composer, type ComposerHandle, type Pending } from "./Composer";
import { LiveReply } from "./LiveReply";
import { Turn, UserBubble } from "./Turn";
import { Welcome } from "./Welcome";

const PIN_PX = 60;
const NONE: never[] = [];

function PlanningLine() {
  const active = useBoard((s) => s.now?.planes?.principal.active ?? null);
  const live = useBoard((s) => s.principalLive);
  const send = useBoard((s) => s.drawerSend);
  if (!active && !isFlying(live)) return null;
  const id = live?.id ?? active?.id ?? "";
  return (
    <div className="flex items-center gap-3 rounded-[14px] border border-dashed border-principal/25 px-4 py-2.5 text-sm">
      <Spinner className="shrink-0 text-principal" />
      <button type="button" className="min-w-0 flex-1 truncate text-left text-ink-2 hover:text-ink" onClick={() => send({ type: "showFlight" })}>
        <span className="text-principal">Principal</span>
        {active && <span className="tag mx-2">{priorityCode(active.priority)}</span>}
        {live?.origin || active?.topic}
      </button>
      <Link to={`/activation/${encodeURIComponent(id)}`} className="inline-flex shrink-0 items-center gap-0.5 text-xs font-medium text-ink-3 hover:text-ink">
        Open
        <ArrowUpRight className="h-3 w-3" />
      </Link>
    </div>
  );
}

export function LiveView() {
  const chat = useBoard((s) => s.chat);
  const chatLive = useBoard((s) => s.chatLive);
  const inbox = useBoard((s) => s.now?.inbox) ?? NONE;
  const [params] = useSearchParams();
  const focusTurn = params.get("turn");
  const deepLink = !!(focusTurn || params.get("approval") || params.get("join"));
  const scroller = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const composer = useRef<ComposerHandle>(null);
  const pinned = useRef(!deepLink);
  const lastTop = useRef(0);
  const [away, setAway] = useState(false);
  const [pending, setPending] = useState<Pending | null>(null);
  const [lit, setLit] = useState<string | null>(null);

  const turns = chat?.turns ?? [];
  const lastUserTurnId = useMemo(() => {
    for (let i = turns.length - 1; i >= 0; i--) {
      if (turns[i].origin === "userSay") return turns[i].turnId;
    }
    return null;
  }, [turns]);
  // The conversation's record of a sent message replaces it as soon as a newer user turn arrives.
  useEffect(() => {
    if (pending && lastUserTurnId && lastUserTurnId !== pending.lastUserTurnId) setPending(null);
  }, [lastUserTurnId, pending]);

  const tracePace = useBoard((s) => {
    const p = s.now?.planes?.principal;
    const t = s.now?.today;
    const activeWorkers = s.now?.processes.filter((proc) => proc.task && proc.step.kind !== "idle").length ?? 0;
    return `${turns.length}:${p?.active?.id ?? ""}:${p?.decisionsToday ?? 0}:${activeWorkers}:${t?.done ?? 0}:${t?.failed ?? 0}:${t?.blocked ?? 0}`;
  });
  const traces = useApi<TraceList>(chat ? `/api/traces?hours=720&limit=400&p=${encodeURIComponent(tracePace)}` : null);
  const byTurn = useMemo(() => {
    const map = new Map<string, TraceSummary>();
    for (const t of traces.data?.traces ?? []) for (const id of t.turnIds) map.set(id, t);
    return map;
  }, [traces.data]);

  const toBottom = (smooth = false) => {
    const el = scroller.current;
    if (!el) return;
    // A smooth scroll across a long history takes seconds: land a screen short, glide the rest.
    if (smooth && el.scrollHeight - el.scrollTop - el.clientHeight > el.clientHeight * 2) {
      el.scrollTop = el.scrollHeight - el.clientHeight * 2;
      lastTop.current = el.scrollTop;
    }
    el.scrollTo({ top: el.scrollHeight, behavior: smooth ? "smooth" : "auto" });
  };

  // Follow what grows only while pinned.
  useLayoutEffect(() => {
    const el = content.current;
    if (!el) return;
    const observer = new ResizeObserver(() => {
      if (pinned.current) toBottom();
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    if (!focusTurn || !chat) return;
    const el = document.getElementById(`turn-${focusTurn}`);
    if (!el) return;
    pinned.current = false;
    el.scrollIntoView({ block: "center" });
    setLit(focusTurn);
    const t = window.setTimeout(() => setLit(null), 2600);
    return () => window.clearTimeout(t);
  }, [focusTurn, !!chat]);

  // Only the reader scrolling up lets go of the bottom: a smooth jump down passes through gaps
  // wider than PIN_PX, and text that grows meanwhile moves the bottom away from where it aimed.
  const onScroll = () => {
    const el = scroller.current!;
    const gap = el.scrollHeight - el.scrollTop - el.clientHeight;
    const up = el.scrollTop < lastTop.current - 1;
    lastTop.current = el.scrollTop;
    if (gap < PIN_PX) pinned.current = true;
    else if (up) pinned.current = false;
    setAway(!pinned.current);
  };

  const streaming = isFlying(chatLive);
  const empty = chat !== null && turns.length === 0 && !pending && !streaming;

  let lastDay = "";
  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      {/* First in the document, so it is the page's first textarea; drawn last. */}
      <div className="order-2 shrink-0 px-4 pb-4 md:px-8 md:pb-6">
        <div className="relative mx-auto max-w-[760px]">
          <div className="pointer-events-none absolute inset-x-0 -top-8 h-8 bg-gradient-to-b from-surface/0 to-surface" />
          {/* Centred by its row, not by a translate: the motion's own transform would replace it. */}
          <div className="pointer-events-none absolute inset-x-0 -top-12 z-10 flex justify-center">
            <AnimatePresence>
              {away && (
                <motion.button
                  type="button"
                  initial={{ opacity: 0, y: 6 }}
                  animate={{ opacity: 1, y: 0 }}
                  exit={{ opacity: 0, y: 6 }}
                  onClick={() => {
                    pinned.current = true;
                    setAway(false);
                    toBottom(true);
                  }}
                  className="pointer-events-auto inline-flex items-center gap-1.5 rounded-full border bg-raised px-3.5 py-1.5 text-xs font-medium text-ink shadow-lift hover:bg-sunken"
                >
                  {streaming ? <span className="dot breathe bg-chat text-chat" /> : <ArrowDown className="h-3.5 w-3.5" />}
                  {streaming ? "Lucia is writing" : "Jump to latest"}
                </motion.button>
              )}
            </AnimatePresence>
          </div>
          <Composer
            ref={composer}
            onSent={(p) => {
              setPending(p);
              pinned.current = true;
              window.setTimeout(() => toBottom(true), 0);
            }}
            onFailed={() => setPending(null)}
          />
        </div>
      </div>
      <div ref={scroller} onScroll={onScroll} className="order-1 min-h-0 flex-1 overflow-y-auto">
        <div ref={content} className={clsx("mx-auto flex min-h-full max-w-[760px] flex-col px-5 pb-10 md:px-8", empty ? "pt-6" : "pt-10")}>
          {chat === null ? (
            <div className="mt-auto space-y-8">
              <Skeleton lines={2} className="ml-auto w-1/2" />
              <Skeleton lines={4} />
            </div>
          ) : empty ? (
            <Welcome onPick={(t) => composer.current?.fill(t)} />
          ) : (
            <div className="mt-auto space-y-9">
              {turns.length >= 120 && <p className="text-center text-xs text-ink-3">Older turns are in Traces.</p>}
              {turns.map((turn) => {
                const day = dayLabel(turn.at);
                const divider = day !== lastDay;
                lastDay = day;
                return (
                  <Fragment key={turn.turnId}>
                    {divider && (
                      <div className="flex items-center gap-4 pt-2" role="separator">
                        <span className="h-px flex-1 bg-ink/[0.07]" />
                        <span className="text-2xs font-medium text-ink-3">{day}</span>
                        <span className="h-px flex-1 bg-ink/[0.07]" />
                      </div>
                    )}
                    <Turn turn={turn} trace={byTurn.get(turn.turnId)} highlight={lit === turn.turnId} />
                  </Fragment>
                );
              })}
              {pending && <UserBubble text={pending.text} place={pending.place} pending />}
              {streaming && <LiveReply live={chatLive!} />}
            </div>
          )}
          <div className={clsx("space-y-4", !empty && "mt-10")}>
            <PlanningLine />
            <NeedsYou items={inbox} />
          </div>
        </div>
      </div>
    </div>
  );
}
