// Live (`/`): the conversation with Lucia, centred and quiet, with what needs the user just above
// the box to talk to her. It follows new words while the reader is at the bottom (within 60px)
// until they scroll up; then a pill leads back. `?turn=`, `?approval=`, `?join=` focus their item,
// and fall back to the latest words when it is not here.
//
// What streams re-draws only itself: the conversation's settled turns are one memoized list, and
// the reply being written subscribes to its own flight, so a piece of text never re-draws the rest.
import clsx from "clsx";
import { ArrowDown, ArrowUpRight } from "lucide-react";
import { Fragment, memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Link, useSearchParams } from "react-router-dom";
import type { ChatTurn, InboxItem, TraceList, TraceSummary } from "@/api/types";
import { isFollowUp, tracesShownOnce } from "@/lib/attachments";
import { isFlying } from "@/lib/flight";
import { dayLabel, priorityCode } from "@/lib/format";
import { useApi, useSettled } from "@/lib/useApi";
import { useProgressive } from "@/lib/useProgressive";
import { useBoard } from "@/store";
import { NeedsYou } from "@/components/needs/NeedsYou";
import { ErrorNote, Skeleton, Spinner } from "@/components/ui";
import { Composer, type ComposerHandle, type Pending } from "./Composer";
import { LiveReply } from "./LiveReply";
import { Turn, UserBubble } from "./Turn";
import { Welcome } from "./Welcome";

const PIN_PX = 60;
/** A click this recent inside the conversation means the reader opened something: what grows
 * then is theirs to read, not a reason to follow the bottom. */
const CLICK_HOLD_MS = 900;

function PlanningLine() {
  const active = useBoard((s) => s.now?.planes?.principal.active ?? null);
  const flying = useBoard((s) => isFlying(s.principalLive));
  const liveId = useBoard((s) => s.principalLive?.id ?? null);
  const liveOrigin = useBoard((s) => s.principalLive?.origin ?? "");
  const send = useBoard((s) => s.drawerSend);
  if (!active && !flying) return null;
  const id = liveId ?? active?.id ?? "";
  return (
    <div className="flex items-center gap-3 rounded-lg border border-dashed border-principal/25 px-4 py-2.5 text-sm">
      <Spinner className="shrink-0 text-principal" />
      <button type="button" className="min-w-0 flex-1 truncate text-left text-ink-2 hover:text-ink" onClick={() => send({ type: "showFlight" })}>
        <span className="text-principal">Principal</span>
        {active && <span className="tag mx-2">{priorityCode(active.priority)}</span>}
        {liveOrigin || active?.topic}
      </button>
      <Link to={`/activation/${encodeURIComponent(id)}`} className="inline-flex shrink-0 items-center gap-0.5 text-xs font-medium text-ink-3 hover:text-ink">
        Open
        <ArrowUpRight className="h-3 w-3" />
      </Link>
    </div>
  );
}

/** The settled conversation: drawn again only when a turn, its trace, or the highlight changes. */
const TurnList = memo(function TurnList({ turns, byTurn, lit }: { turns: ChatTurn[]; byTurn: Map<string, TraceSummary>; lit: string | null }) {
  // A reply and the lookup that follows it are one exchange: one trace card, on the lookup.
  const traceHidden = useMemo(() => tracesShownOnce(turns, (id) => byTurn.get(id)?.id), [turns, byTurn]);
  const days = useMemo(() => {
    const now = Date.now();
    return turns.map((turn) => dayLabel(turn.at, now));
  }, [turns]);
  return (
    <>
      {turns.map((turn, i) => {
        const divider = i === 0 || days[i] !== days[i - 1];
        return (
          <Fragment key={turn.turnId}>
            {divider && (
              <div className="flex items-center gap-4 pt-2" role="separator">
                <span className="h-px flex-1 bg-ink/[0.07]" />
                <span className="text-2xs font-medium text-ink-3">{days[i]}</span>
                <span className="h-px flex-1 bg-ink/[0.07]" />
              </div>
            )}
            <Turn
              turn={turn}
              trace={byTurn.get(turn.turnId)}
              highlight={lit === turn.turnId}
              followUp={!divider && isFollowUp(turns, i)}
              hideTrace={traceHidden.has(turn.turnId)}
              answeredLater={isFollowUp(turns, i + 1)}
            />
          </Fragment>
        );
      })}
    </>
  );
});

/** What is on its way: the messages just sent, and the replies being written or just finished.
 * Spaced as a settled turn is, so nothing jumps when they become one. */
function Tail({ pending }: { pending: Pending[] }) {
  const live = useBoard((s) => (isFlying(s.chatLive) ? s.chatLive : null));
  const settling = useBoard((s) => s.chatSettling);
  if (!pending.length && !live && !settling.length) return null;
  return (
    <div className="space-y-5">
      {pending.map((p) => (
        <UserBubble key={p.id} text={p.text} place={p.place} status={p.status} />
      ))}
      {settling.map((s) => (
        <LiveReply key={`${s.id}:${s.startedAt}`} live={s} />
      ))}
      {live && <LiveReply live={live} />}
    </div>
  );
}

/** The inbox as it stands, the same array while nothing in it changed. */
function useInbox(): InboxItem[] {
  const key = useBoard((s) => JSON.stringify(s.now?.inbox ?? []));
  return useMemo(() => JSON.parse(key) as InboxItem[], [key]);
}

export function LiveView() {
  const chat = useBoard((s) => s.chat);
  const streaming = useBoard((s) => isFlying(s.chatLive) || s.chatSettling.length > 0);
  const conn = useBoard((s) => s.conn);
  const toast = useBoard((s) => s.toast);
  const inbox = useInbox();
  const [params] = useSearchParams();
  const focusTurn = params.get("turn");
  const deepLink = !!(focusTurn || params.get("approval") || params.get("join"));
  const scroller = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const composer = useRef<ComposerHandle>(null);
  const pinned = useRef(!deepLink);
  const lastTop = useRef(0);
  const clickedAt = useRef(0);
  const [away, setAway] = useState(false);
  const [pending, setPending] = useState<Pending[]>([]);
  const [lit, setLit] = useState<string | null>(null);

  const turns = chat?.turns ?? EMPTY;
  // The newest turns are drawn at once and the older ones above them while the page is idle: two
  // hundred replies, each its own Markdown, drawn in one frame held the page for a moment on
  // opening. A linked turn is drawn at once, however old.
  const focusIndex = focusTurn ? turns.findIndex((t) => t.turnId === focusTurn) : -1;
  const drawn = useProgressive(turns.length, focusIndex >= 0 ? turns.length - 1 - focusIndex : 0, 10, 20);
  const shownTurns = useMemo(() => turns.slice(Math.max(0, turns.length - drawn)), [turns, drawn]);
  // A message sent is dropped once the conversation's record of it arrives: a user turn after the
  // one that was newest when it was sent, holding its words.
  useEffect(() => {
    if (!pending.length) return;
    setPending((list) => {
      const next = list.filter((p) => !recordedTurn(turns, p));
      return next.length === list.length ? list : next;
    });
  }, [turns, pending.length]);

  const tracePace = useBoard((s) => {
    const p = s.now?.planes?.principal;
    const t = s.now?.today;
    const activeWorkers = s.now?.processes.filter((proc) => proc.task && proc.step.kind !== "idle").length ?? 0;
    // The newest turn by id, not by count: the conversation shown stops growing at 200 turns.
    const newest = turns.length ? turns[turns.length - 1].turnId : "";
    return `${newest}:${p?.active?.id ?? ""}:${p?.decisionsToday ?? 0}:${activeWorkers}:${t?.done ?? 0}:${t?.failed ?? 0}:${t?.blocked ?? 0}`;
  });
  // The traces of the turns on screen only, back to the oldest of them, and asked again once the
  // planes have held still a moment: a request cut short here still runs to its end on the board.
  const oldestAt = turns.length ? turns[0].at : null;
  const hours = oldestAt ? Math.min(720, Math.max(1, Math.ceil((Date.now() - Date.parse(oldestAt)) / 3_600_000) + 1)) : 24;
  const pace = useSettled(tracePace, 1500, !!chat);
  const traces = useApi<TraceList>(chat ? `/api/traces?hours=${hours}&limit=400&p=${encodeURIComponent(pace)}` : null, undefined, { keep: true });
  // A trace that did not change keeps its object, so only the turns whose trace moved draw again
  // when the list is read anew (every few seconds while anything runs).
  const lastByTurn = useRef(new Map<string, TraceSummary>());
  const byTurn = useMemo(() => {
    const before = new Map<string, { summary: TraceSummary; text: string }>();
    for (const t of lastByTurn.current.values()) before.set(t.id, { summary: t, text: JSON.stringify(t) });
    const map = new Map<string, TraceSummary>();
    let changed = false;
    for (const t of traces.data?.traces ?? []) {
      const was = before.get(t.id);
      const kept = was && was.text === JSON.stringify(t) ? was.summary : t;
      for (const id of t.turnIds) {
        map.set(id, kept);
        if (lastByTurn.current.get(id) !== kept) changed = true;
      }
    }
    if (!changed && map.size === lastByTurn.current.size) return lastByTurn.current;
    lastByTurn.current = map;
    return map;
  }, [traces.data]);

  const toBottom = useCallback((smooth = false) => {
    const el = scroller.current;
    if (!el) return;
    // A smooth scroll across a long history takes seconds: land a screen short, glide the rest.
    if (smooth && el.scrollHeight - el.scrollTop - el.clientHeight > el.clientHeight * 2) {
      el.scrollTop = el.scrollHeight - el.clientHeight * 2;
      lastTop.current = el.scrollTop;
    }
    el.scrollTo({ top: el.scrollHeight, behavior: smooth ? "smooth" : "auto" });
  }, []);

  // Older turns drawn above a reader who scrolled up keep what they read where it was (WebKit does
  // not anchor the scroll by itself); one at the bottom stays at the bottom.
  const height = useRef(0);
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const grew = el.scrollHeight - height.current;
    if (!pinned.current && height.current > 0 && grew > 0) el.scrollTop += grew;
    height.current = el.scrollHeight;
  }, [drawn]);

  // Follow what grows only while pinned, and not what the reader just opened.
  useLayoutEffect(() => {
    const el = content.current;
    if (!el) return;
    const observer = new ResizeObserver(() => {
      if (pinned.current && Date.now() - clickedAt.current > CLICK_HOLD_MS) toBottom();
      if (scroller.current) height.current = scroller.current.scrollHeight;
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [toBottom]);

  // A deep link to a turn: bring it into view and mark it; a turn not loaded falls back to the
  // latest words, said so.
  useEffect(() => {
    if (!focusTurn || !chat) return;
    const el = document.getElementById(`turn-${focusTurn}`);
    if (!el) {
      pinned.current = true;
      toBottom();
      toast(false, "That message is older than the conversation shown here; it is in Traces.");
      return;
    }
    pinned.current = false;
    el.scrollIntoView({ block: "center" });
    setLit(focusTurn);
    const t = window.setTimeout(() => setLit(null), 2600);
    return () => window.clearTimeout(t);
  }, [focusTurn, !!chat]);

  // An approval or join link whose card is gone (already answered): the latest words instead.
  useEffect(() => {
    if (!chat || focusTurn) return;
    const approval = params.get("approval");
    const join = params.get("join");
    if (!approval && !join) return;
    const there = inbox.some((item) => (item.kind === "approval" && item.id === approval) || (item.kind === "join" && (item.code === join || item.id === join)));
    if (!there) {
      pinned.current = true;
      toBottom();
    }
  }, [!!chat]);

  // Only the reader scrolling up lets go of the bottom: a smooth jump down passes through gaps
  // wider than PIN_PX, and text that grows meanwhile moves the bottom away from where it aimed.
  const onScroll = () => {
    const el = scroller.current!;
    const gap = el.scrollHeight - el.scrollTop - el.clientHeight;
    const up = el.scrollTop < lastTop.current - 1;
    lastTop.current = el.scrollTop;
    if (gap < PIN_PX) pinned.current = true;
    else if (up) pinned.current = false;
    setAway((was) => (was === !pinned.current ? was : !pinned.current));
  };

  const empty = chat !== null && turns.length === 0 && !pending.length && !streaming;

  const onSent = useCallback(
    (p: Pending) => {
      setPending((list) => [...list, p]);
      pinned.current = true;
      window.setTimeout(() => toBottom(true), 0);
    },
    [toBottom],
  );
  const onSettled = useCallback((id: number, status: Pending["status"] | null) => {
    setPending((list) => (status === null ? list.filter((p) => p.id !== id) : list.map((p) => (p.id === id ? { ...p, status } : p))));
  }, []);

  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      {/* First in the document, so it is the page's first textarea; drawn last. */}
      <div className="order-2 shrink-0 px-4 pb-4 md:px-8 md:pb-6">
        <div className="relative mx-auto max-w-[760px]">
          <div className="pointer-events-none absolute inset-x-0 -top-8 h-8 bg-gradient-to-b from-surface/0 to-surface" />
          {/* Centred by its row, not by a translate: the motion's own transform would replace it. */}
          <div className="pointer-events-none absolute inset-x-0 -top-12 z-10 flex justify-center">
            {away && (
                <button
                  type="button"
                  onClick={() => {
                    pinned.current = true;
                    setAway(false);
                    toBottom(true);
                  }}
                  className="in-up pointer-events-auto inline-flex items-center gap-1.5 rounded-full border bg-raised px-3.5 py-1.5 text-xs font-medium text-ink shadow-lift hover:bg-sunken"
                >
                  {streaming ? <span className="dot breathe bg-chat text-chat" /> : <ArrowDown className="h-3.5 w-3.5" />}
                  {streaming ? "Lucia is writing" : "Jump to latest"}
                </button>
              )}
          </div>
          <Composer ref={composer} onSent={onSent} onSettled={onSettled} />
        </div>
      </div>
      <div
        ref={scroller}
        onScroll={onScroll}
        onPointerDown={() => {
          clickedAt.current = Date.now();
        }}
        className="order-1 min-h-0 flex-1 overflow-y-auto"
      >
        <div ref={content} className={clsx("mx-auto flex min-h-full max-w-[760px] flex-col px-5 pb-10 md:px-8", empty ? "pt-6" : "pt-10")}>
          {chat === null ? (
            conn === "down" ? (
              <div className="mt-auto">
                <ErrorNote error="The board is not answering. It is tried again by itself; the conversation shows as soon as it answers." onRetry={() => window.location.reload()} />
              </div>
            ) : (
              <div className="mt-auto space-y-8" aria-busy="true" aria-label="Loading the conversation">
                <Skeleton lines={2} className="ml-auto w-1/2" />
                <Skeleton lines={4} />
              </div>
            )
          ) : empty ? (
            <Welcome onPick={(t) => composer.current?.fill(t)} />
          ) : (
            // Spaced by a gap, not space-y: its sibling selector made every turn drawn above the
            // others (older turns filling in) restyle all of them, some 25 ms each time.
            <div className="mt-auto flex flex-col gap-9">
              {turns.length >= 200 && drawn >= turns.length && <p className="text-center text-xs text-ink-3">Older turns are in Traces.</p>}
              <TurnList turns={shownTurns} byTurn={byTurn} lit={lit} />
              <Tail pending={pending} />
            </div>
          )}
          <div className={clsx("space-y-4", !empty && "mt-10")}>
            <PlanningLine />
            <NeedsYou items={inbox} onAnswer={(t) => composer.current?.fill(t)} />
          </div>
        </div>
      </div>
    </div>
  );
}

const EMPTY: ChatTurn[] = [];

/** Whether the conversation now holds the user turn a sent message became. */
function recordedTurn(turns: ChatTurn[], p: Pending): boolean {
  let after = p.lastUserTurnId === null;
  for (const turn of turns) {
    if (!after) {
      after = turn.turnId === p.lastUserTurnId;
      continue;
    }
    if (turn.origin === "userSay" && turn.userText?.includes(p.text)) return true;
  }
  // The turn it was sent after is out of the window: any newer user turn with its words counts.
  return !after && turns.some((turn) => turn.origin === "userSay" && turn.userText?.includes(p.text) && turn.at >= p.sentAt);
}
