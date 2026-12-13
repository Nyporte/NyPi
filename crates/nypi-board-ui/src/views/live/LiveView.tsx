// Live (`/`): the conversation with Lucia, centred and quiet. What waits on the user is part of it
// (decision D146), each thing once: a decision Lucia asked for is the bubble of its own turn, marked
// while it waits, and an approval, a join request, or an alert is an entity of hers at the
// conversation's tail (Waiting.tsx). There is no box of
// them beside the conversation. While the reader is at the bottom (within 60px) the view follows
// what the conversation writes (turns, the reply being written, messages sent, what waits), never
// what the reader opens; scrolling up lets go, and a pill leads back. `?turn=`, `?approval=`, and
// `?join=` lead to their entity at a glide and mark it for a moment, falling back to the latest
// words when it is not here; the top bar's capsule leads to the next entity that waits each time it
// is pressed. Files dropped anywhere on the view are attached to the message being written
// (decision D141), and an image the user attached opens in the lightbox, from a bubble or from the
// composer. A reply's choices (decision D144) are sent, or put in the composer to be changed,
// through the composer itself, so a pick is a message like any other.
//
// What streams re-draws only itself: the conversation's settled turns are one memoized list, and
// the reply being written subscribes to its own flight, so a piece of text never re-draws the rest.
import clsx from "clsx";
import { ArrowDown, Paperclip } from "lucide-react";
import { Fragment, memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useSearchParams } from "react-router-dom";
import type { ChatTurn, InboxItem, TraceList, TraceSummary, UserAttachment } from "@/api/types";
import { hoursBack } from "@/lib/traceIndex";
import { isFollowUp, tracesShownOnce } from "@/lib/attachments";
import { acceptingDecisions, type Decision, decisions } from "@/lib/decisions";
import { isFlying } from "@/lib/flight";
import { dayLabel } from "@/lib/format";
import { linkedNeed, needOrder, nextNeed, settledNeeds, tailNeeds, turnAnchor, type Visit, waitingDecisions } from "@/lib/needs";
import { useApi } from "@/lib/useApi";
import { type Claims, reconcile } from "@/lib/pending";
import { useProgressive } from "@/lib/useProgressive";
import { useBoard } from "@/store";
import { ErrorNote, Skeleton } from "@/components/ui";
import { Composer, type ComposerHandle, type Pending } from "./Composer";
import { choiceSender, type Decide, DecideProvider } from "./decide";
import { openReplyTargets } from "./replyTarget";
import { DismissedProvider } from "./dismiss";
import { FollowProvider } from "./follow";
import { Lightbox, LightboxProvider, type Shown } from "./Lightbox";
import { LiveReply } from "./LiveReply";
import { Turn, UserBubble } from "./Turn";
import { WaitingTail } from "./Waiting";
import { Welcome } from "./Welcome";

const PIN_PX = 60;
/** How long an entity the reader was led to stays marked. */
const LIT_MS = 2600;

/** The settled conversation: drawn again only when a turn, the traces (`rev`), the highlight (`lit`,
 * an entity's DOM id), or what waits changes, and then each turn only when its own trace's summary,
 * its decision's standing, or its place in what waits is another. */
const TurnList = memo(function TurnList({ turns, byTurn, rev, lit, decided, waiting, accepting }: {
  turns: ChatTurn[];
  byTurn: Map<string, TraceSummary>;
  rev: number;
  lit: string | null;
  decided: Map<string, Decision>;
  /** The turns that wait on the user, each with its key in the inbox (decision D146). */
  waiting: ReadonlyMap<string, string>;
  /** The decisions whose answer is on its way or not yet finished (`受理中`), and the user turns
   * that carry such an answer. */
  accepting: ReadonlySet<string>;
}) {
  // A reply and the lookup that follows it are one exchange: one trace card, on the lookup.
  // `byTurn` changes in place; `rev` counts its changes.
  const traceHidden = useMemo(() => tracesShownOnce(turns, (id) => byTurn.get(id)?.id), [turns, byTurn, rev]);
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
              highlight={lit === turnAnchor(turn.turnId)}
              followUp={!divider && isFollowUp(turns, i)}
              hideTrace={traceHidden.has(turn.turnId)}
              answeredLater={isFollowUp(turns, i + 1)}
              decision={decided.get(turn.turnId)}
              waiting={waiting.get(turn.turnId)}
              accepting={accepting.has(turn.turnId)}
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
        <UserBubble key={p.id} text={p.text} files={p.attachments} place={p.place} status={p.status} />
      ))}
      {settling.map((s) => (
        <LiveReply key={`${s.id}:${s.startedAt}`} live={s} />
      ))}
      {live && <LiveReply live={live} />}
    </div>
  );
}

/** The inbox as it stands: the same array while nothing in it changed (the store keeps it so). */
function useInbox(): InboxItem[] {
  return useBoard((s) => s.now?.inbox ?? NO_ITEMS);
}

const NO_ITEMS: InboxItem[] = [];

/** Whether a drag carries files (not words or a link dragged from the page). */
function carriesFiles(e: { dataTransfer: DataTransfer | null }): boolean {
  return !!e.dataTransfer && Array.from(e.dataTransfer.types).includes("Files");
}

/** Files dragged over the Live view: shown while they are over it, attached when dropped. Entering
 * and leaving each child counts, so moving across the turns never flickers; a drop elsewhere on the
 * page is refused rather than opened by the browser in place of the board. */
function useFileDrop(root: React.RefObject<HTMLElement>, onFiles: (files: File[]) => void) {
  const [over, setOver] = useState(false);
  const depth = useRef(0);
  useEffect(() => {
    const reset = () => {
      depth.current = 0;
      setOver(false);
    };
    const elsewhere = (e: DragEvent) => {
      if (!carriesFiles(e) || root.current?.contains(e.target as Node)) return;
      e.preventDefault();
      if (e.dataTransfer) e.dataTransfer.dropEffect = "none";
      if (e.type === "drop") reset();
    };
    window.addEventListener("dragover", elsewhere);
    window.addEventListener("drop", elsewhere);
    window.addEventListener("dragend", reset);
    return () => {
      window.removeEventListener("dragover", elsewhere);
      window.removeEventListener("drop", elsewhere);
      window.removeEventListener("dragend", reset);
    };
  }, [root]);
  const handlers = {
    onDragEnter: (e: React.DragEvent) => {
      if (!carriesFiles(e)) return;
      e.preventDefault();
      depth.current += 1;
      setOver(true);
    },
    onDragOver: (e: React.DragEvent) => {
      if (!carriesFiles(e)) return;
      e.preventDefault();
      e.dataTransfer.dropEffect = "copy";
    },
    onDragLeave: (e: React.DragEvent) => {
      if (!carriesFiles(e)) return;
      depth.current = Math.max(0, depth.current - 1);
      if (depth.current === 0) setOver(false);
    },
    onDrop: (e: React.DragEvent) => {
      if (!carriesFiles(e)) return;
      e.preventDefault();
      depth.current = 0;
      setOver(false);
      const files = Array.from(e.dataTransfer.files);
      if (files.length) onFiles(files);
    },
  };
  return { over, handlers };
}

export function LiveView() {
  const chat = useBoard((s) => s.chat);
  const streaming = useBoard((s) => isFlying(s.chatLive) || s.chatSettling.length > 0);
  const conn = useBoard((s) => s.conn);
  const toast = useBoard((s) => s.toast);
  const inbox = useInbox();
  const hasNow = useBoard((s) => s.now !== null);
  const [params] = useSearchParams();
  const focusTurn = params.get("turn");
  const deepLink = !!(focusTurn || params.get("approval") || params.get("join"));
  const scroller = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const composer = useRef<ComposerHandle>(null);
  const pinned = useRef(!deepLink);
  const lastTop = useRef(0);
  const claims = useRef<Claims>(new Map());
  const [away, setAway] = useState(false);
  const [pending, setPending] = useState<Pending[]>([]);
  // The entity the reader was led to, by its DOM id: marked for a moment.
  const [lit, setLit] = useState<string | null>(null);
  const root = useRef<HTMLDivElement>(null);
  const drop = useFileDrop(root, useCallback((files: File[]) => composer.current?.attach(files), []));
  const [shown, setShown] = useState<Shown | null>(null);
  const openImage = useCallback((list: readonly UserAttachment[], index: number) => setShown({ list, index }), []);
  const closeImage = useCallback(() => setShown(null), []);
  const moveImage = useCallback((index: number) => setShown((s) => (s ? { ...s, index } : s)), []);

  const turns = chat?.turns ?? EMPTY;
  // Match each recorded or pending reply to the decision it addresses.
  const decided = useMemo(() => decisions(turns, pending), [turns, pending]);
  // What waits on the user (decision D146), placed. The inbox is the board's; the page only knows
  // sooner what is settled already (dismissed here, or a decision answered since), and says so to
  // the store, whose count every badge reads. The turns that wait are marked where they stand, and
  // everything else is an entity at the tail.
  const held = useBoard((s) => s.settledNeeds);
  const setSettledNeeds = useBoard((s) => s.setSettledNeeds);
  // A previous view may have counted an in-flight send as settled. Only a successful
  // dismissal can suppress a decision independently of the current turn receipts.
  const [dismissed, setDismissed] = useState<ReadonlySet<string>>(() => new Set());
  const dismiss = useCallback((key: string) => setDismissed((was) => new Set(was).add(key)), []);
  const settled = useMemo(() => settledNeeds(inbox, decided, dismissed, held), [inbox, decided, dismissed, held]);
  useEffect(() => {
    if (settled !== held) setSettledNeeds(settled);
  }, [settled, held, setSettledNeeds]);
  const waiting = useMemo(() => waitingDecisions(inbox, settled), [inbox, settled]);
  // What a draft in the box may still address: the record and confirmed dismissals only, so a send
  // the board refuses puts its target back (replyTarget.ts); nothing is known before `now`.
  const openDecisions = useMemo(() => openReplyTargets(hasNow ? inbox : null, turns, dismissed), [hasNow, inbox, turns, dismissed]);
  // The answers still being taken in: a message on its way, or a recorded one not yet finished
  // whose decision is still open (a decision dismissed or closed takes its 受理中 with it).
  const accepting = useMemo(() => acceptingDecisions(turns, pending, openDecisions), [turns, pending, openDecisions]);
  const tail = useMemo(() => tailNeeds(inbox, settled), [inbox, settled]);
  const order = useMemo(() => needOrder(turns, waiting, tail), [turns, waiting, tail]);

  // The newest turns are drawn at once and the older ones above them while the page is idle: two
  // hundred replies, each its own Markdown, drawn in one frame held the page for a moment on
  // opening. A linked turn is drawn at once, however old, and so is one the reader is led to (`reach`,
  // counted from the newest).
  const focusIndex = focusTurn ? turns.findIndex((t) => t.turnId === focusTurn) : -1;
  const [reach, setReach] = useState(0);
  const drawn = useProgressive(turns.length, Math.max(reach, focusIndex >= 0 ? turns.length - 1 - focusIndex : 0), 10, 20);
  const shownTurns = useMemo(() => turns.slice(Math.max(0, turns.length - drawn)), [turns, drawn]);
  // A message sent is dropped once the conversation's record of it arrives, one for one
  // (lib/pending.ts): two "好" sent in a row are two bubbles until both are recorded.
  useEffect(() => {
    if (!pending.length) return;
    const found = reconcile(pending, turns, claims.current);
    claims.current = found.claims;
    if (found.pending === pending) return;
    const left = new Set(found.pending);
    // Messages sent since this render are kept, whatever was found.
    setPending((list) => list.filter((p) => left.has(p) || !pending.includes(p)));
  }, [turns, pending]);

  // The traces of the turns on screen (decision D122): read once, back to the oldest of them, when
  // the conversation first shows, and again only when the stream reconnected or missed some;
  // between, the stream's `traces` events change the one each changed trace in the store.
  const traceIndex = useBoard((s) => s.traceIndex);
  const traceRev = useBoard((s) => s.traceRev);
  const traceSync = useBoard((s) => s.traceSync);
  const loadTraces = useBoard((s) => s.loadTraces);
  const [traceQuery, setTraceQuery] = useState<string | null>(null);
  const hasChat = !!chat;
  useEffect(() => {
    if (!hasChat) return;
    const oldestAt = useBoard.getState().chat?.turns[0]?.at ?? null;
    // `sync` makes each read its own address, so a read again is not taken for the one before.
    setTraceQuery(`/api/traces?hours=${hoursBack(oldestAt, Date.now())}&limit=400&sync=${traceSync}`);
  }, [hasChat, traceSync]);
  const traces = useApi<TraceList>(traceQuery, undefined, { keep: true });
  useEffect(() => {
    if (traces.data) loadTraces(traces.data.traces);
  }, [traces.data, loadTraces]);
  const byTurn = traceIndex.byTurn;
  // A choice picked goes out through the composer; one at a time, so a double click sends once.
  const [sendingChoice, setSendingChoice] = useState<string | null>(null);
  const [pickChoice] = useState(() => choiceSender((reply, turnId) => composer.current?.say(reply, turnId) ?? Promise.resolve(false), setSendingChoice));
  // A settled decision's chip gives no turn: its words go in as the user's own, addressed to nothing.
  const editChoice = useCallback((reply: string, turnId?: string) => composer.current?.fill(reply, turnId ? { keep: true, replyTo: turnId } : { keep: true }), []);
  const decide = useMemo<Decide>(() => ({ pick: pickChoice, edit: editChoice, sending: sendingChoice }), [pickChoice, editChoice, sendingChoice]);
  const fillComposer = useCallback((text: string) => composer.current?.fill(text), []);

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

  // A link followed while the page is open lets go of the bottom before anything grows or scrolls;
  // each link, not only the first (`params` changes only with the address's query).
  useLayoutEffect(() => {
    if (deepLink) pinned.current = false;
  }, [deepLink, params]);

  /** Brings an entity into view at a glide: centred, or its top just under the view's when it is
   * taller than the view. Where it ends decides whether the reader stays with the latest words. */
  const glideTo = useCallback((el: HTMLElement) => {
    const box = scroller.current;
    if (!box) return;
    const top = box.scrollTop + el.getBoundingClientRect().top - box.getBoundingClientRect().top;
    const room = box.clientHeight - el.offsetHeight;
    const target = Math.max(0, Math.min(box.scrollHeight - box.clientHeight, room > 0 ? top - room / 2 : top - 24));
    const atBottom = box.scrollHeight - box.clientHeight - target < PIN_PX;
    pinned.current = atBottom;
    setAway(!atBottom);
    // A glide across a long history takes seconds: it starts a screen away from where it ends.
    const gap = target - box.scrollTop;
    if (Math.abs(gap) > box.clientHeight * 1.5) {
      box.scrollTop = target - Math.sign(gap) * box.clientHeight;
      lastTop.current = box.scrollTop;
    }
    box.scrollTo({ top: target, behavior: "smooth" });
  }, []);

  // Where the reader is being led: an entity's DOM id, shown once it is drawn.
  const [leading, setLeading] = useState<string | null>(null);
  const lead = useCallback((anchor: string) => {
    const all = useBoard.getState().chat?.turns ?? EMPTY;
    const at = all.findIndex((turn) => turnAnchor(turn.turnId) === anchor);
    // A turn further back than what is drawn so far is drawn at once.
    if (at >= 0) setReach((was) => Math.max(was, all.length - 1 - at));
    setLeading(anchor);
  }, []);
  useEffect(() => {
    if (!leading) return;
    const el = document.getElementById(leading);
    if (!el) {
      // Not drawn yet: `drawn` brings it. With everything drawn it is gone (answered meanwhile).
      if (drawn >= turns.length) setLeading(null);
      return;
    }
    glideTo(el);
    setLit(leading);
    setLeading(null);
  }, [leading, drawn, turns.length, glideTo]);
  useEffect(() => {
    if (!lit) return;
    const timer = window.setTimeout(() => setLit(null), LIT_MS);
    return () => window.clearTimeout(timer);
  }, [lit]);

  /** Down to the bottom, if the reader is pinned there. */
  const follow = useCallback(() => {
    if (pinned.current) toBottom();
  }, [toBottom]);

  // Older turns drawn above a reader who scrolled up keep what they read where it was (WebKit does
  // not anchor the scroll by itself); one at the bottom stays at the bottom (below).
  const height = useRef(0);
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const grew = el.scrollHeight - height.current;
    if (!pinned.current && height.current > 0 && grew > 0) el.scrollTop += grew;
    height.current = el.scrollHeight;
  }, [drawn]);

  // What the conversation writes moves a pinned reader down with it: its turns (and older ones
  // drawn above), their traces, the messages just sent, and the entities that wait at its tail. The
  // reply being written says so itself (`useFollowOutput`), so its every piece does not draw this
  // view again.
  useLayoutEffect(follow, [follow, shownTurns, traceRev, pending, tail]);

  // The window, or the box to talk in, changing the conversation's height keeps a pinned reader at
  // the bottom; and so does the type face arriving after the first words were laid out. Observed
  // before the conversation (below), so a resize is followed before its growth is judged.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const observer = new ResizeObserver(follow);
    observer.observe(el);
    let live = true;
    void document.fonts.ready.then(() => live && follow());
    return () => {
      live = false;
      observer.disconnect();
    };
  }, [follow]);

  // Growth nobody announced is the reader's: a trace or a step they opened. When it takes the bottom
  // out of reach, the bottom is let go, so what is written next waits behind the pill instead of
  // pulling them away from what they opened. Announced growth was followed before this sees it.
  useLayoutEffect(() => {
    const el = content.current;
    if (!el) return;
    const observer = new ResizeObserver(() => {
      const box = scroller.current;
      if (!box) return;
      const grew = box.scrollHeight > height.current;
      height.current = box.scrollHeight;
      if (!grew || !pinned.current || box.scrollHeight - box.scrollTop - box.clientHeight < PIN_PX) return;
      // Until the type face is in, what grows is its words taking their final size.
      if (document.fonts.status !== "loaded") return toBottom();
      pinned.current = false;
      setAway(true);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [toBottom]);

  // A deep link to a turn: lead to it and mark it; a turn not loaded falls back to the latest
  // words, said so. (The linked turn is drawn at once, so it is on the page when this looks.)
  useEffect(() => {
    if (!focusTurn || !chat) return;
    const anchor = turnAnchor(focusTurn);
    if (!document.getElementById(anchor)) {
      pinned.current = true;
      toBottom();
      toast(false, "这条消息早于当前显示的对话，可在 Trace 中查看。");
      return;
    }
    lead(anchor);
  }, [focusTurn, !!chat]);

  // An approval's or a join request's link leads to its entity; one that is gone (already
  // answered) gives the latest words instead. Decided once for each link, when both the
  // conversation and what waits (`now`) are here, and not again as the inbox changes: answering
  // the entity must not move the reader.
  useEffect(() => {
    if (!hasChat || !hasNow || focusTurn) return;
    const approval = params.get("approval");
    const join = params.get("join");
    if (!approval && !join) return;
    const anchor = linkedNeed(inbox, approval, join);
    if (anchor) return lead(anchor);
    pinned.current = true;
    toBottom();
  }, [hasChat, hasNow, params]);

  // The top bar's capsule (the phone's tab) leads to what waits: the first open entity, then the
  // next each time it is pressed, round again after the last. A request is taken once, with the
  // entities as they stand then.
  const needJump = useBoard((s) => s.needJump);
  const visited = useRef<Visit | null>(null);
  useEffect(() => {
    if (needJump === null || !hasChat || !hasNow || useBoard.getState().needJump === null) return;
    useBoard.getState().takeNeedJump();
    const next = nextNeed(order, visited.current);
    visited.current = next;
    if (next) lead(next.anchor);
  }, [needJump, hasChat, hasNow]);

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
    <LightboxProvider value={openImage}>
      <div ref={root} className="relative flex min-h-0 flex-1 flex-col" {...drop.handlers}>
        {drop.over && (
          <div className="in-fade pointer-events-none absolute inset-2 z-30 grid place-items-center rounded-xl border-2 border-dashed border-accent/35 bg-surface/85 backdrop-blur-[2px] md:inset-4">
            <div className="flex flex-col items-center gap-2 text-center">
              <span className="grid h-11 w-11 place-items-center rounded-full bg-accent/10 text-accent">
                <Paperclip className="h-5 w-5" />
              </span>
              <p className="text-md font-medium text-ink">松开以附加图片或文件</p>
              <p className="text-xs text-ink-3">每条消息最多 8 个，每个不超过 20 MB</p>
            </div>
          </div>
        )}
        <div className="pointer-events-none absolute inset-x-0 top-0 z-10 h-6 bg-gradient-to-b from-surface to-surface/0" />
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
                    {streaming ? "Lucia 正在输入" : "回到最新"}
                  </button>
                )}
            </div>
            <Composer ref={composer} onSent={onSent} onSettled={onSettled} openDecisions={openDecisions} />
          </div>
        </div>
        <div
          ref={scroller}
          onScroll={onScroll}
          className="order-1 min-h-0 flex-1 overflow-y-auto"
        >
          <div ref={content} className={clsx("mx-auto flex min-h-full max-w-[760px] flex-col px-5 pb-10 md:px-8", empty ? "pt-6" : "pt-10")}>
            {chat === null ? (
              conn === "down" ? (
                <div className="mt-auto">
                  <ErrorNote error="Board 暂无响应，正在自动重连；恢复后即显示对话。" onRetry={() => window.location.reload()} />
                </div>
              ) : (
                <div className="mt-auto space-y-8" aria-busy="true" aria-label="正在加载对话">
                  <Skeleton lines={2} className="ml-auto w-1/2" />
                  <Skeleton lines={4} />
                </div>
              )
            ) : (
              <DismissedProvider value={dismiss}>
                {empty && <Welcome onPick={fillComposer} />}
                {/* Spaced by a gap, not space-y: its sibling selector made every turn drawn above the
                    others (older turns filling in) restyle all of them, some 25 ms each time. Empty
                    (a new conversation with nothing waiting), it takes no room under the welcome. */}
                <div className={clsx("flex flex-col gap-9", !empty && "mt-auto")}>
                  {!empty && (
                    <>
                      {turns.length >= 200 && drawn >= turns.length && <p className="text-center text-xs text-ink-3">更早的对话在 Trace 中。</p>}
                      <FollowProvider value={follow}>
                        <DecideProvider value={decide}>
                          <TurnList turns={shownTurns} byTurn={byTurn} rev={traceRev} lit={lit} decided={decided} waiting={waiting} accepting={accepting} />
                        </DecideProvider>
                        <Tail pending={pending} />
                      </FollowProvider>
                    </>
                  )}
                  {/* What waits and is not a turn of its own: Lucia's entities, nearest the box. */}
                  <WaitingTail items={tail} lit={lit} />
                </div>
              </DismissedProvider>
            )}
          </div>
        </div>
        {shown && <Lightbox shown={shown} onIndex={moveImage} onClose={closeImage} />}
      </div>
    </LightboxProvider>
  );
}

const EMPTY: ChatTurn[] = [];
