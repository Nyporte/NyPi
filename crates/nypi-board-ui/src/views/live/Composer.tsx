// The box to talk to Lucia: Enter sends (never while an input method is choosing; on a touch
// keyboard, which has no Shift, Enter is a new line and the button sends), Shift+Enter is a new
// line, a failed send puts the words and files back. "Anywhere" chooses where the user speaks from.
// Files (decision D141) come by the paperclip, a paste, or a drop anywhere on the Live view, upload
// at once, and wait in a strip above the words; a paste past 3,000 characters or 50 lines is folded
// into a text file, which "展开" puts back as words. The draft, its files, and the place outlive a
// visit to another view; the place also outlives the tab (decision D144: lib/stickyPlace.ts), and its
// × goes back to "不限位置" in one click. An `@` where a word begins opens a menu of goals, project
// folders, tasks, and vault notes (lib/mentions.ts): picking one puts a reference in the words, and a
// goal or folder with a place on disk becomes the place when neither a device nor a folder is set. A
// draft addressed to a decision lets go of it once the decision closes, and a message the board
// refused because its decision had closed comes back as words addressed to nothing (replyTarget.ts).
// It is the first <textarea> on the page, which NyPi.app's New Message focuses.
import clsx from "clsx";
import { ArrowUp, Check, ChevronDown, CircleDot, FileText, FolderOpen, MapPin, Monitor, Paperclip, Square, Target, X, type LucideIcon } from "lucide-react";
import { forwardRef, useCallback, useEffect, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState } from "react";
import { act } from "@/api/client";
import type { ActionResult, UserAttachment } from "@/api/types";
import { chatProcess } from "@/lib/derive";
import { isComposing, isSendKey } from "@/lib/keys";
import { useMedia } from "@/lib/media";
import { type MentionItem, type MentionKind, type MentionToken, mentionAt, mentionItems, mentionPlace, rankMentions, replaceMention } from "@/lib/mentions";
import { goalProjects, placeKey, placeLabel, recentSpots, sayAction } from "@/lib/places";
import { loadDraft, pageStores, rememberPlace, saveDraft } from "@/lib/stickyPlace";
import { attachmentUrl, shouldFold } from "@/lib/userAttachments";
import { useBoard } from "@/store";
import { Spinner, TwoStepButton } from "@/components/ui";
import { ComposerFiles } from "./ComposerFiles";
import { keptReplyTo, reattachedReplyTo } from "./replyTarget";
import { isReady, useAttachments } from "./useAttachments";
import { useVaultIndex } from "./useVaultIndex";

export interface Pending {
  id: number;
  text: string;
  replyTo?: string;
  /** The files it named, as the board took them. */
  attachments: UserAttachment[];
  place: string | null;
  /** The newest user turn id when sent: the turn it becomes comes after it. */
  lastUserTurnId: string | null;
  sentAt: string;
  /** `sending` until the board took it; `sent` after, until its turn is in the conversation. */
  status: "sending" | "sent";
}

let pendingSeq = 0;

/** The draft, its files that are in, and the place, kept for the tab's life (a visit to Traces does
 * not lose them); the place is kept for the next tab and the next start too. */
const STORES = pageStores();

function Option({ on, onClick, children }: { on: boolean; onClick: () => void; children: React.ReactNode }) {
  return (
    <button type="button" onClick={onClick} aria-pressed={on} className={clsx("flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-sm transition-colors", on ? "bg-ink/[0.06] text-ink" : "text-ink-2 hover:bg-ink/[0.04]")}>
      <span className="flex-1 truncate">{children}</span>
      {on && <Check className="h-3.5 w-3.5 shrink-0 text-accent" />}
    </button>
  );
}

export interface ComposerHandle {
  /** Puts `text` in the box, the caret after it; with `keep`, after a draft already there. Addressed
   * to `replyTo` when given; with `keep` and none given, the draft keeps whatever it addressed. */
  fill(text: string, opts?: { keep?: boolean; replyTo?: string }): void;
  /** Sends `text` as the user's message, from the place set, as the send button does, leaving the
   * draft as it is (decision D144: a choice picked beneath a reply). False when it did not go: a
   * message already on its way, or the board refused it (its words are then put in the box). */
  say(text: string, turnId: string): Promise<boolean>;
  /** Files dropped on the Live view. */
  attach(files: File[]): void;
}

/** What the box and its mirror share, so the mirror's words wrap where the box's do. */
const TEXT = "px-4 pb-1 pt-3.5 text-md leading-[1.5] touch:text-base";

/** Lets the box scroll when its mirror's words reach past the limit; written only when that
 * changes. The mirror is never collapsed to be measured, so nothing above it moves. */
function scrollsPast(mirror: HTMLDivElement | null, area: HTMLTextAreaElement | null) {
  if (!mirror || !area) return;
  const overflow = mirror.scrollHeight > mirror.clientHeight + 1 ? "auto" : "hidden";
  if (area.style.overflowY !== overflow) area.style.overflowY = overflow;
}

/** A pause in typing tells the hub a message is coming (decision D120): it opens the model's
 * connection and recalls memories for the draft, so the reply has less to wait for. */
const TYPING_PAUSE_MS = 700;

function PlacePicker({ device, folder, setDevice, setFolder, onClose }: { device: string | null; folder: string; setDevice: (d: string | null) => void; setFolder: (f: string) => void; onClose: () => void }) {
  const allDevices = useBoard((s) => s.now?.devices);
  const chatTurns = useBoard((s) => s.chat?.turns);
  const campaigns = useBoard((s) => s.now?.campaigns);
  // The vault's goals are read as the picker opens; until then (or if that fails) those the
  // snapshot's campaigns carry.
  const vault = useVaultIndex(true);
  const devices = (allDevices ?? []).filter((d) => d.connected && d.role === "node").map((d) => d.name);
  const turns = chatTurns ?? [];
  const spots = recentSpots(turns);
  const projects = goalProjects(vault?.goals ?? (campaigns ?? []).flatMap((g) => (g.goal ? [g.goal] : []))).filter((p) => !spots.some((s) => placeKey(s) === placeKey(p.spot)));
  const ref = useRef<HTMLDivElement>(null);
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => {
    field.current?.focus();
  }, []);
  useEffect(() => {
    const onDown = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node) && !(e.target as HTMLElement).closest("[data-place-chip]")) onClose();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    document.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey, true);
    return () => {
      document.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey, true);
    };
  }, [onClose]);
  return (
    <div
      ref={ref}
      role="dialog"
      aria-label="对话位置"
      className="in-up absolute bottom-full left-0 z-20 mb-2 w-[300px] origin-bottom-left rounded-lg border bg-raised p-2 shadow-float"
    >
      <p className="px-2.5 pb-1 pt-1 text-2xs font-medium text-ink-3">设备</p>
      <Option on={device === null} onClick={() => setDevice(null)}>
        Hub
      </Option>
      {devices.map((d) => (
        <Option key={d} on={device === d} onClick={() => setDevice(d)}>
          {d}
        </Option>
      ))}
      {spots.length > 0 && (
        <>
          <p className="px-2.5 pb-1 pt-2.5 text-2xs font-medium text-ink-3">最近位置</p>
          {spots.map((s) => (
            <Option
              key={placeKey(s)}
              on={device === s.device && folder.trim() === s.folder}
              onClick={() => {
                setDevice(s.device);
                setFolder(s.folder);
              }}
            >
              {s.label}
            </Option>
          ))}
        </>
      )}
      {projects.length > 0 && (
        <>
          <p className="px-2.5 pb-1 pt-2.5 text-2xs font-medium text-ink-3">目标项目</p>
          {projects.map((p) => (
            <Option
              key={placeKey(p.spot)}
              on={device === p.spot.device && folder.trim() === p.spot.folder}
              onClick={() => {
                setDevice(p.spot.device);
                setFolder(p.spot.folder);
              }}
            >
              <span className="block truncate">{p.goal}</span>
              <span className="block truncate font-mono text-2xs text-ink-3">{p.spot.label}</span>
            </Option>
          ))}
        </>
      )}
      <label className="block px-2.5 pb-1 pt-2.5">
        <span className="text-2xs font-medium text-ink-3">文件夹</span>
        <input ref={field} className="field mt-1 h-8 font-mono text-xs touch:text-base" placeholder="~/projects/site" value={folder} onChange={(e) => setFolder(e.target.value)} />
      </label>
      <div className="flex justify-between px-1.5 pt-1.5">
        <button
          type="button"
          className="btn btn-quiet btn-sm"
          onClick={() => {
            setDevice(null);
            setFolder("");
          }}
        >
          不限位置
        </button>
        <button type="button" className="btn btn-sm" onClick={onClose}>
          完成
        </button>
      </div>
    </div>
  );
}

const MENTION_ICON: Record<MentionKind, LucideIcon> = { goal: Target, folder: FolderOpen, task: CircleDot, note: FileText };
const MENTION_KIND: Record<MentionKind, string> = { goal: "目标", folder: "文件夹", task: "任务", note: "笔记" };

/** The `@` menu, above the box: the box keeps the focus and the keys (the Composer reads them), so
 * a row is picked by the pointer without taking the focus from it. */
function MentionMenu({ items, active, onPick, onHover }: { items: MentionItem[]; active: number; onPick: (item: MentionItem) => void; onHover: (index: number) => void }) {
  const list = useRef<HTMLUListElement>(null);
  useEffect(() => {
    list.current?.querySelector<HTMLElement>(`[data-index="${active}"]`)?.scrollIntoView({ block: "nearest" });
  }, [active]);
  return (
    <div className="in-up absolute bottom-full left-0 z-20 mb-2 w-full max-w-[460px] origin-bottom-left overflow-hidden rounded-lg border bg-raised shadow-float">
      <ul ref={list} id="composer-mentions" role="listbox" aria-label="引用" className="max-h-[300px] overflow-y-auto p-1.5">
        {items.map((item, i) => {
          const Icon = MENTION_ICON[item.kind];
          return (
            <li
              key={item.key}
              id={`mention-${i}`}
              data-index={i}
              role="option"
              aria-selected={i === active}
              onMouseDown={(e) => {
                // The box keeps the focus, and with it the caret the words go in at.
                e.preventDefault();
                onPick(item);
              }}
              onMouseMove={() => i !== active && onHover(i)}
              className={clsx("flex cursor-pointer items-center gap-2.5 rounded-md px-2.5 py-1.5", i === active ? "bg-ink/[0.06]" : "")}
            >
              <Icon className={clsx("h-3.5 w-3.5 shrink-0", i === active ? "text-accent" : "text-ink-3")} />
              <span className="min-w-0 flex-1">
                <span className={clsx("block truncate text-sm text-ink", item.kind === "note" && "font-mono text-xs")}>{item.label}</span>
                {item.detail && <span className="block truncate text-2xs text-ink-3">{item.detail}</span>}
              </span>
              <span className="shrink-0 text-2xs text-ink-3">{MENTION_KIND[item.kind]}</span>
            </li>
          );
        })}
      </ul>
      <p className="hidden border-t px-3 py-1.5 text-2xs text-ink-3 sm:block">
        <span className="kbd">↑</span>
        <span className="kbd">↓</span> 选择 · <span className="kbd">↵</span> 插入 · <span className="kbd">esc</span> 关闭
      </p>
    </div>
  );
}

const NO_GOALS: never[] = [];

export const Composer = forwardRef<
  ComposerHandle,
  {
    onSent: (p: Pending) => void;
    onSettled: (id: number, status: Pending["status"] | null) => void;
    /** The decisions a draft may still address (`openReplyTargets`), null before the board's first
     * snapshot. */
    openDecisions?: ReadonlyMap<string, string> | null;
    className?: string;
  }
>(function Composer({ onSent, onSettled, openDecisions = null, className }, handle) {
  const area = useRef<HTMLTextAreaElement>(null);
  const chip = useRef<HTMLButtonElement>(null);
  const [initial] = useState(() => loadDraft(STORES.session, STORES.local));
  const [replyTo, setReplyTo] = useState(initial.replyTo);
  // The target as it is now, for a refusal that finishes after an await.
  const replyNow = useRef(replyTo);
  replyNow.current = replyTo;
  // A decision answered, settled, or dismissed meanwhile is let go of (and so is the draft's saved
  // target, below); not before the board's first snapshot says what is open.
  useEffect(() => {
    const kept = keptReplyTo(replyTo, openDecisions);
    if (kept !== replyTo) setReplyTo(kept);
  }, [replyTo, openDecisions]);
  const [text, setText] = useState(initial.text);
  // The words as they are now, for what finishes after an await.
  const latest = useRef(text);
  latest.current = text;
  const [busy, setBusy] = useState(false);
  // Read at once by a second send in the same moment, before `busy` is drawn.
  const sending = useRef(false);
  const [picking, setPicking] = useState(false);
  const [device, setDevice] = useState<string | null>(initial.device);
  const [folder, setFolder] = useState(initial.folder);
  const files = useAttachments(initial.attachments);
  const picker = useRef<HTMLInputElement>(null);
  const ready = files.items.filter(isReady);
  const uploading = files.items.some((i) => i.state === "uploading");
  // Only what the box shows: its id, not the whole process, which is new with every snapshot.
  const answering = useBoard((s) => chatProcess(s.now)?.id ?? null);
  const touch = useMedia("(pointer: coarse)");
  // The box is as tall as its mirror (below), up to 38% of the window. Only past that does it
  // scroll, and only then may it show a bar: said when it changes, after a key or when the window's
  // height moves the limit.
  const mirror = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => scrollsPast(mirror.current, area.current), [text]);
  useEffect(() => {
    const fit = () => scrollsPast(mirror.current, area.current);
    window.addEventListener("resize", fit);
    return () => window.removeEventListener("resize", fit);
  }, []);
  const signalled = useRef("");
  useEffect(() => {
    const draft = text.trim();
    if (draft.length < 6 || draft === signalled.current) return;
    const timer = window.setTimeout(() => {
      signalled.current = draft;
      void act({ action: "typing", text: draft }, { silent: true });
    }, TYPING_PAUSE_MS);
    return () => window.clearTimeout(timer);
  }, [text]);
  useEffect(
    () => saveDraft({ text, replyTo, device, folder, attachments: files.items.filter(isReady).map((i) => ({ attachment: i.attachment, ...(i.pasted ? { pastedLines: i.pasted.lines } : {}) })) }, STORES.session),
    [text, replyTo, device, folder, files.items],
  );
  // The place the user chooses is remembered for the next tab and start; only when it changes, so
  // a tab opening at its own place leaves the one chosen in another alone.
  const keptPlace = useRef({ device: initial.device, folder: initial.folder.trim() });
  useEffect(() => {
    const now = { device, folder: folder.trim() };
    if (now.device === keptPlace.current.device && now.folder === keptPlace.current.folder) return;
    keptPlace.current = now;
    rememberPlace(now, STORES.local);
  }, [device, folder]);
  const closePicker = useCallback(() => {
    setPicking(false);
    chip.current?.focus();
  }, []);
  const clearPlace = () => {
    setDevice(null);
    setFolder("");
    setPicking(false);
    area.current?.focus();
  };

  /** The caret in the box, followed for the `@` menu; null while the box is not focused. */
  const [caret, setCaret] = useState<number | null>(null);
  /** The `@` of a menu the user closed with Escape: it stays closed until another `@word` begins. */
  const [dismissed, setDismissed] = useState<number | null>(null);
  const [activeMention, setActiveMention] = useState({ query: "", index: 0 });
  const token: MentionToken | null = caret === null ? null : mentionAt(text, caret);
  const mentioning = !!token && token.start !== dismissed;
  useEffect(() => {
    if (dismissed !== null && token?.start !== dismissed) setDismissed(null);
  }, [dismissed, token?.start]);
  const campaigns = useBoard((s) => s.now?.campaigns);
  const graph = useBoard((s) => s.now?.graph);
  const chatTurns = useBoard((s) => s.chat?.turns);
  const vault = useVaultIndex(mentioning);
  // What may be named, made once the menu opens and again only when what it is made of changes.
  const mentionPool = useMemo(() => {
    if (!mentioning) return [];
    const goals = vault?.goals ?? (campaigns ?? NO_GOALS).flatMap((g) => (g.goal ? [g.goal] : []));
    const order = (state: string) => (state === "running" || state === "waiting" || state === "blocked" ? 0 : 1);
    const tasks = [...(graph ?? [])].sort((a, b) => order(a.state) - order(b.state));
    const notes = (vault?.folders ?? []).flatMap((f) => f.notes).sort((a, b) => b.modified.localeCompare(a.modified));
    return mentionItems({ goals, spots: recentSpots(chatTurns ?? [], 6), tasks, notes });
  }, [mentioning, vault, campaigns, graph, chatTurns]);
  const mentions = mentioning ? rankMentions(mentionPool, token!.query) : [];
  const menuOpen = mentions.length > 0;
  const active = menuOpen && activeMention.query === token!.query ? Math.min(activeMention.index, mentions.length - 1) : 0;
  const moveMention = (index: number) => setActiveMention({ query: token?.query ?? "", index });

  /** The `@word` replaced by what `item` names; a goal or folder with a place on disk becomes the
   * place when no folder is set. */
  const chooseMention = (item: MentionItem) => {
    if (!token) return;
    const next = replaceMention(latest.current, token, item.insert);
    setText(next.text);
    const brought = mentionPlace(item.spot, device, folder);
    if (brought) {
      setDevice(brought.device);
      setFolder(brought.folder);
    }
    setCaret(next.caret);
    window.setTimeout(() => {
      area.current?.focus();
      area.current?.setSelectionRange(next.caret, next.caret);
    }, 0);
  };

  /** One message out: its waiting bubble at once, then the board's answer. `restore` puts back what
   * a refused message took from the box, given the board's answer when there was one. */
  const deliver = async (said: string, attachments: UserAttachment[], target: string | undefined, restore: (refused: ActionResult | null) => void): Promise<boolean> => {
    if (sending.current) return false;
    sending.current = true;
    setBusy(true);
    const userTurns = useBoard.getState().chat?.turns.filter((t) => t.origin === "userSay") ?? [];
    const lastUserTurnId = userTurns[userTurns.length - 1]?.turnId ?? null;
    const id = ++pendingSeq;
    onSent({ id, text: said, replyTo: target, attachments, place, lastUserTurnId, sentAt: new Date().toISOString(), status: "sending" });
    try {
      const result = await act(sayAction(said, attachments, device, folder, target), { quiet: true });
      if (!result.ok) {
        onSettled(id, null);
        restore(result);
        return false;
      }
      onSettled(id, "sent");
      return true;
    } catch {
      onSettled(id, null);
      restore(null);
      return false;
    } finally {
      sending.current = false;
      setBusy(false);
    }
  };

  useImperativeHandle(handle, () => ({
    fill(t: string, opts?: { keep?: boolean; replyTo?: string }) {
      if (opts?.replyTo !== undefined || !opts?.keep) setReplyTo(opts?.replyTo);
      const now = latest.current;
      const next = opts?.keep && now.trim() ? (t ? `${now.trimEnd()}\n${t}` : now) : t;
      setText(next);
      // The caret after what was put in, ready for the user's words.
      window.setTimeout(() => {
        const el = area.current;
        if (!el) return;
        el.focus();
        el.setSelectionRange(el.value.length, el.value.length);
      }, 0);
    },
    say(t: string, target: string) {
      const said = t.trim();
      if (!said) return Promise.resolve(false);
      // The words of a choice the board refused wait in the box, unless something is being written
      // or another decision was picked to answer meanwhile; addressed again only while their decision
      // is still open.
      return deliver(said, [], target, (refused) => {
        const picked = replyNow.current;
        if (latest.current.trim() || (picked && picked !== target)) return;
        setReplyTo(reattachedReplyTo(target, refused?.outcome ?? null, { typed: false, picked }));
        setText(said);
      });
    },
    attach(dropped: File[]) {
      if (files.attach(dropped)) area.current?.focus();
    },
  }));

  /** A folded paste back as words, where the caret is (or after the words), and its file taken off.
   * Its words are this page's while it holds them, else read back from the board. */
  const expand = async (key: number) => {
    const item = files.items.find((i) => i.key === key);
    if (!item?.pasted) return;
    let words = item.pasted.text;
    if (words === undefined && item.attachment) {
      try {
        const response = await fetch(attachmentUrl(item.attachment.path), { credentials: "same-origin" });
        if (!response.ok) throw new Error(String(response.status));
        words = await response.text();
      } catch {
        useBoard.getState().toast(false, "无法读回这段粘贴文本");
        return;
      }
    }
    if (words === undefined) return;
    files.remove(key);
    const el = area.current;
    const now = latest.current;
    const [from, to] = el && document.activeElement === el ? [el.selectionStart, el.selectionEnd] : [now.length, now.length];
    const before = now.slice(0, from);
    const glue = before && !before.endsWith("\n") ? "\n" : "";
    const caretAt = before.length + glue.length + words.length;
    setText(`${before}${glue}${words}${now.slice(to)}`);
    window.setTimeout(() => {
      area.current?.focus();
      area.current?.setSelectionRange(caretAt, caretAt);
    }, 0);
  };

  const onPaste = (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const data = e.clipboardData;
    const pastedFiles = Array.from(data.files);
    const words = data.getData("text/plain");
    // A spreadsheet's cells come with a picture of them too: words beside pictures alone are words.
    const picturesOfWords = !!words.trim() && pastedFiles.every((f) => f.type.startsWith("image/"));
    if (pastedFiles.length && !picturesOfWords) {
      e.preventDefault();
      void files.attachPasted(pastedFiles);
      return;
    }
    if (words && shouldFold(words) && files.fold(words)) e.preventDefault();
  };
  const place = placeLabel(device, folder);

  const canSend = (!!text.trim() || ready.length > 0) && !busy && !uploading;

  const send = async () => {
    const said = text.trim();
    if (!canSend || sending.current) return;
    const sent = files.takeReady();
    const attachments = sent.map((i) => i.attachment);
    setText("");
    area.current?.focus();
    setReplyTo(undefined);
    await deliver(said, attachments, replyTo, (refused) => {
      // A decision that closed meanwhile is not addressed again: the words wait as a message of
      // the user's own, to send as they are. One picked in the box meanwhile stays addressed.
      const typed = !!latest.current.trim();
      setReplyTo((picked) => reattachedReplyTo(replyTo, refused?.outcome ?? null, { typed, picked }));
      // The words and files go back into the box, unless something new was typed or attached meanwhile.
      setText((now) => (now.trim() ? now : said));
      files.restore(sent);
    });
  };

  const onKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    // The `@` menu has the arrows, Enter, Tab, and Escape while it is open; never while an input
    // method is choosing a word, whose own keys these are.
    if (menuOpen && !isComposing(e)) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        const step = e.key === "ArrowDown" ? 1 : -1;
        moveMention((active + step + mentions.length) % mentions.length);
        return;
      }
      if ((e.key === "Enter" && !e.shiftKey) || (e.key === "Tab" && !e.shiftKey)) {
        e.preventDefault();
        chooseMention(mentions[active]);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setDismissed(token!.start);
        return;
      }
    }
    if (!touch && isSendKey(e)) {
      e.preventDefault();
      void send();
    }
  };

  return (
    <div className={clsx("relative", className)}>
      {picking && <PlacePicker device={device} folder={folder} setDevice={setDevice} setFolder={setFolder} onClose={closePicker} />}
      {menuOpen && !picking && <MentionMenu items={mentions} active={active} onPick={chooseMention} onHover={moveMention} />}
      <div className="rounded-xl border bg-raised shadow-lift transition-shadow focus-within:shadow-float">
        {replyTo && <div className="flex items-center gap-2 px-3 pt-2 text-xs text-ink-2">
          <span>回复决策 {replyTo}</span>
          <button type="button" onClick={() => setReplyTo(undefined)}>取消回复</button>
        </div>}
        <ComposerFiles items={files.items} onRemove={files.remove} onRetry={files.retry} onExpand={(key) => void expand(key)} />
        {/* The box over an unseen copy of its words, in one grid cell: the copy's height (up to the
            limit) is the row's, so the box grows with its words without its height being set by script.
            The copy is a <div>, so the box stays the page's first <textarea>. */}
        <div className="grid">
          <textarea
            ref={area}
            data-composer
            rows={1}
            value={text}
            onChange={(e) => {
              setText(e.target.value);
              setCaret(e.target.selectionStart);
            }}
            onSelect={(e) => setCaret(e.currentTarget.selectionStart)}
            onFocus={(e) => setCaret(e.currentTarget.selectionStart)}
            onBlur={() => setCaret(null)}
            onPaste={onPaste}
            onKeyDown={onKeyDown}
            placeholder="给 Lucia 发消息"
            aria-label="给 Lucia 发消息"
            aria-autocomplete="list"
            aria-controls={menuOpen ? "composer-mentions" : undefined}
            aria-activedescendant={menuOpen ? `mention-${active}` : undefined}
            enterKeyHint={touch ? "enter" : "send"}
            className={clsx("col-start-1 row-start-1 block h-full w-full resize-none overflow-y-hidden bg-transparent text-ink outline-none placeholder:text-ink-3", TEXT)}
          />
          <div ref={mirror} aria-hidden className={clsx("pointer-events-none invisible col-start-1 row-start-1 max-h-[38vh] overflow-hidden whitespace-pre-wrap break-words", TEXT)}>
            {/* A space after a last line break, which would otherwise not count as a line. */}
            {`${text} `}
          </div>
        </div>
        <div className="flex items-center gap-1.5 px-2.5 pb-2.5 pt-1">
          <input
            ref={picker}
            type="file"
            multiple
            hidden
            tabIndex={-1}
            onChange={(e) => {
              const chosen = Array.from(e.target.files ?? []);
              // Emptied, so choosing the same file again is a change too.
              e.target.value = "";
              if (chosen.length && files.attach(chosen)) area.current?.focus();
            }}
          />
          <button
            type="button"
            onClick={() => picker.current?.click()}
            aria-label="附加图片或文件"
            title="附加图片或文件"
            className="grid h-7 w-7 shrink-0 place-items-center rounded-full text-ink-3 transition-colors hover:bg-ink/[0.05] hover:text-ink-2 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent/40"
          >
            <Paperclip className="h-[15px] w-[15px]" />
          </button>
          {/* The chip opens the picker; its × (a button of its own beside it, so clearing never
              toggles the picker) goes back to "不限位置". */}
          <div data-place-chip className={clsx("inline-flex h-7 min-w-0 max-w-[60%] items-center rounded-full transition-colors", place ? "bg-accent/10 text-accent" : "")}>
            <button
              ref={chip}
              type="button"
              onClick={() => setPicking((p) => !p)}
              aria-expanded={picking}
              title={place ? `位置：${place}` : "选择对话位置"}
              className={clsx(
                "inline-flex h-7 min-w-0 items-center gap-1.5 rounded-full text-xs font-medium transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent/40",
                place ? "pl-2.5 pr-1 hover:bg-accent/[0.08]" : "px-2.5 text-ink-3 hover:bg-ink/[0.05] hover:text-ink-2",
              )}
            >
              {device ? <Monitor className="h-3.5 w-3.5 shrink-0" /> : <MapPin className="h-3.5 w-3.5 shrink-0" />}
              <span className="truncate">{place ?? "不限位置"}</span>
              {!place && <ChevronDown className="h-3 w-3 shrink-0 opacity-70" />}
            </button>
            {place && (
              <button
                type="button"
                onClick={clearPlace}
                aria-label="清除位置，改为不限位置"
                title="不限位置"
                className="mr-0.5 grid h-5 w-5 shrink-0 place-items-center rounded-full opacity-70 transition-[opacity,background-color] hover:bg-accent/15 hover:opacity-100 focus-visible:opacity-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent/40"
              >
                <X className="h-3 w-3" />
              </button>
            )}
          </div>
          <span className="flex-1" />
          <span className="hidden text-2xs text-ink-3 lg:inline">
            <span className="kbd">↵</span> 发送 · <span className="kbd">⇧↵</span> 换行 · <span className="kbd">@</span> 引用
          </span>
          {answering && (
            <TwoStepButton size="sm" icon={<Square className="h-3 w-3" />} armedLabel="确认停止？" onConfirm={() => act({ action: "stop", process: answering }, { done: "已停止" })}>
              停止
            </TwoStepButton>
          )}
          <button
            type="button"
            onClick={send}
            disabled={!canSend}
            aria-label={uploading ? "附件上传中" : "发送"}
            title={uploading ? "附件上传中" : undefined}
            className="grid h-8 w-8 place-items-center rounded-full bg-ink text-canvas transition-[background-color,transform,opacity] duration-200 hover:bg-ink/85 active:scale-95 disabled:bg-ink/[0.12] disabled:text-ink-3"
          >
            {uploading ? <Spinner className="h-3.5 w-3.5" /> : <ArrowUp className="h-4 w-4 stroke-[2.25]" />}
          </button>
        </div>
      </div>
    </div>
  );
});
