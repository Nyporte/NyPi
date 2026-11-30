// The box to talk to Lucia: Enter sends (never while an input method is choosing; on a touch
// keyboard, which has no Shift, Enter is a new line and the button sends), Shift+Enter is a new
// line, a failed send puts the words back. "Anywhere" chooses where the user speaks from. The draft
// and the place outlive a visit to another view. It is the first <textarea> on the page, which
// NyPi.app's New Message focuses.
import clsx from "clsx";
import { ArrowUp, Check, ChevronDown, MapPin, Monitor, Square } from "lucide-react";
import { forwardRef, useCallback, useEffect, useImperativeHandle, useLayoutEffect, useRef, useState } from "react";
import { act } from "@/api/client";
import { chatProcess } from "@/lib/derive";
import { isSendKey } from "@/lib/keys";
import { useMedia } from "@/lib/media";
import { placeLabel, recentSpots } from "@/lib/places";
import { useBoard } from "@/store";
import { TwoStepButton } from "@/components/ui";

export interface Pending {
  id: number;
  text: string;
  place: string | null;
  /** The newest user turn id when sent: the turn it becomes comes after it. */
  lastUserTurnId: string | null;
  sentAt: string;
  /** `sending` until the board took it; `sent` after; `unanswered` when no chat model answers. */
  status: "sending" | "sent" | "unanswered";
}

let pendingSeq = 0;

/** The draft and the place, kept for the tab's life (a visit to Traces does not lose them). */
const DRAFT_KEY = "nypi.composer";
function loadDraft(): { text: string; device: string | null; folder: string } {
  try {
    const kept = JSON.parse(sessionStorage.getItem(DRAFT_KEY) ?? "null") as { text?: string; device?: string | null; folder?: string } | null;
    return { text: kept?.text ?? "", device: kept?.device ?? null, folder: kept?.folder ?? "" };
  } catch {
    return { text: "", device: null, folder: "" };
  }
}
function saveDraft(text: string, device: string | null, folder: string) {
  try {
    sessionStorage.setItem(DRAFT_KEY, JSON.stringify({ text, device, folder }));
  } catch {
    // Storage refused (private mode): the draft lives as long as the view.
  }
}

function Option({ on, onClick, children }: { on: boolean; onClick: () => void; children: React.ReactNode }) {
  return (
    <button type="button" onClick={onClick} aria-pressed={on} className={clsx("flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-sm transition-colors", on ? "bg-ink/[0.06] text-ink" : "text-ink-2 hover:bg-ink/[0.04]")}>
      <span className="flex-1 truncate">{children}</span>
      {on && <Check className="h-3.5 w-3.5 shrink-0 text-accent" />}
    </button>
  );
}

export interface ComposerHandle {
  fill(text: string): void;
}

/** A copy of the box off the page, where its words are measured. Measuring the box itself meant
 * collapsing it, which moved the conversation above it and laid the page out twice at a key. */
let ruler: HTMLTextAreaElement | null = null;

/** The box as tall as its words, up to 38% of the window; it scrolls (and shows a bar) only past
 * that. Its height is written only when it changes, so a key that adds no line moves nothing.
 * `width` is the box's, kept by an observer: reading it here would lay the page out once more. */
function fit(area: HTMLTextAreaElement | null, width: number) {
  if (!area || !width) return;
  if (!ruler) {
    ruler = document.createElement("textarea");
    ruler.setAttribute("aria-hidden", "true");
    ruler.tabIndex = -1;
    ruler.rows = 1;
    Object.assign(ruler.style, { position: "fixed", left: "-10000px", top: "0", visibility: "hidden", pointerEvents: "none", height: "0", minHeight: "0", maxHeight: "none", overflow: "hidden" });
    document.body.appendChild(ruler);
  }
  if (ruler.className !== area.className) ruler.className = area.className;
  if (ruler.style.width !== `${width}px`) ruler.style.width = `${width}px`;
  ruler.value = area.value;
  const needed = ruler.scrollHeight;
  const max = Math.round(window.innerHeight * 0.38);
  const height = `${Math.min(needed, max)}px`;
  if (area.style.height !== height) area.style.height = height;
  const overflow = needed > max ? "auto" : "hidden";
  if (area.style.overflowY !== overflow) area.style.overflowY = overflow;
}

/** A pause in typing tells the hub a message is coming (decision D120): it opens the model's
 * connection and recalls memories for the draft, so the reply has less to wait for. */
const TYPING_PAUSE_MS = 700;

function PlacePicker({ device, folder, setDevice, setFolder, onClose }: { device: string | null; folder: string; setDevice: (d: string | null) => void; setFolder: (f: string) => void; onClose: () => void }) {
  const allDevices = useBoard((s) => s.now?.devices);
  const chatTurns = useBoard((s) => s.chat?.turns);
  const devices = (allDevices ?? []).filter((d) => d.connected).map((d) => d.name);
  const turns = chatTurns ?? [];
  const spots = recentSpots(turns);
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
      aria-label="Where you speak from"
      className="in-up absolute bottom-full left-0 z-20 mb-2 w-[300px] origin-bottom-left rounded-lg border bg-raised p-2 shadow-float"
    >
      <p className="px-2.5 pb-1 pt-1 text-2xs font-medium text-ink-3">Device</p>
      <Option on={device === null} onClick={() => setDevice(null)}>
        The hub
      </Option>
      {devices.map((d) => (
        <Option key={d} on={device === d} onClick={() => setDevice(d)}>
          {d}
        </Option>
      ))}
      {spots.length > 0 && (
        <>
          <p className="px-2.5 pb-1 pt-2.5 text-2xs font-medium text-ink-3">Recent places</p>
          {spots.map((s) => (
            <Option
              key={s.label}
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
      <label className="block px-2.5 pb-1 pt-2.5">
        <span className="text-2xs font-medium text-ink-3">Folder</span>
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
          Anywhere
        </button>
        <button type="button" className="btn btn-sm" onClick={onClose}>
          Done
        </button>
      </div>
    </div>
  );
}

export const Composer = forwardRef<
  ComposerHandle,
  { onSent: (p: Pending) => void; onSettled: (id: number, status: Pending["status"] | null) => void; className?: string }
>(function Composer({ onSent, onSettled, className }, handle) {
  const area = useRef<HTMLTextAreaElement>(null);
  const chip = useRef<HTMLButtonElement>(null);
  const [initial] = useState(loadDraft);
  const [text, setText] = useState(initial.text);
  const [busy, setBusy] = useState(false);
  const [picking, setPicking] = useState(false);
  const [device, setDevice] = useState<string | null>(initial.device);
  const [folder, setFolder] = useState(initial.folder);
  // Only what the box shows: its id, not the whole process, which is new with every snapshot.
  const answering = useBoard((s) => chatProcess(s.now)?.id ?? null);
  const touch = useMedia("(pointer: coarse)");
  // The width before the first fit; again when the window or the box's own scroll bar changes it.
  const width = useRef(0);
  useLayoutEffect(() => {
    const el = area.current;
    if (!el) return;
    width.current = el.clientWidth;
    const observer = new ResizeObserver(() => {
      if (el.clientWidth === width.current) return;
      width.current = el.clientWidth;
      fit(el, width.current);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  useLayoutEffect(() => fit(area.current, width.current), [text]);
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
  useEffect(() => saveDraft(text, device, folder), [text, device, folder]);
  const closePicker = useCallback(() => {
    setPicking(false);
    chip.current?.focus();
  }, []);
  useImperativeHandle(handle, () => ({
    fill(t: string) {
      setText(t);
      // The caret after what was put in, ready for the user's words.
      window.setTimeout(() => {
        const el = area.current;
        if (!el) return;
        el.focus();
        el.setSelectionRange(el.value.length, el.value.length);
      }, 0);
    },
  }));
  const place = placeLabel(device, folder);

  const send = async () => {
    const said = text.trim();
    if (!said || busy) return;
    setBusy(true);
    const userTurns = useBoard.getState().chat?.turns.filter((t) => t.origin === "userSay") ?? [];
    const lastUserTurnId = userTurns[userTurns.length - 1]?.turnId ?? null;
    const id = ++pendingSeq;
    onSent({ id, text: said, place, lastUserTurnId, sentAt: new Date().toISOString(), status: "sending" });
    setText("");
    area.current?.focus();
    const f = folder.trim();
    try {
      const result = await act({ action: "say", text: said, ...(device ? { device } : {}), ...(f ? { folder: f } : {}) }, { quiet: true });
      if (!result.ok) {
        onSettled(id, null);
        // The words go back into the box, unless something new was typed meanwhile.
        setText((now) => (now.trim() ? now : said));
        return;
      }
      // Read as it stands now, not as it stood when the message was sent.
      onSettled(id, useBoard.getState().now?.planes?.chat.on === false ? "unanswered" : "sent");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className={clsx("relative", className)}>
      {picking && <PlacePicker device={device} folder={folder} setDevice={setDevice} setFolder={setFolder} onClose={closePicker} />}
      <div className="rounded-xl border bg-raised shadow-lift transition-shadow focus-within:shadow-float">
        <textarea
          ref={area}
          data-composer
          rows={1}
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (!touch && isSendKey(e)) {
              e.preventDefault();
              void send();
            }
          }}
          placeholder="Message Lucia"
          aria-label="Message Lucia"
          enterKeyHint={touch ? "enter" : "send"}
          className="block max-h-[38vh] w-full resize-none bg-transparent px-4 pb-1 pt-3.5 text-md leading-[1.5] text-ink outline-none placeholder:text-ink-3 touch:text-base"
        />
        <div className="flex items-center gap-1.5 px-2.5 pb-2.5 pt-1">
          <button
            ref={chip}
            type="button"
            data-place-chip
            onClick={() => setPicking((p) => !p)}
            aria-expanded={picking}
            className={clsx("inline-flex h-7 max-w-[60%] items-center gap-1.5 rounded-full px-2.5 text-xs font-medium transition-colors", place ? "bg-accent/10 text-accent" : "text-ink-3 hover:bg-ink/[0.05] hover:text-ink-2")}
          >
            {device ? <Monitor className="h-3.5 w-3.5 shrink-0" /> : <MapPin className="h-3.5 w-3.5 shrink-0" />}
            <span className="truncate">{place ?? "Anywhere"}</span>
            <ChevronDown className="h-3 w-3 shrink-0 opacity-70" />
          </button>
          <span className="flex-1" />
          <span className="hidden text-2xs text-ink-3 lg:inline">
            <span className="kbd">↵</span> send · <span className="kbd">⇧↵</span> new line
          </span>
          {answering && (
            <TwoStepButton size="sm" icon={<Square className="h-3 w-3" />} armedLabel="Stop it?" onConfirm={() => act({ action: "stop", process: answering }, { done: "Stopped" })}>
              Stop
            </TwoStepButton>
          )}
          <button
            type="button"
            onClick={send}
            disabled={!text.trim() || busy}
            aria-label="Send"
            className="grid h-8 w-8 place-items-center rounded-full bg-ink text-canvas transition-[background-color,transform,opacity] duration-200 hover:bg-ink/85 active:scale-95 disabled:bg-ink/[0.12] disabled:text-ink-3"
          >
            <ArrowUp className="h-4 w-4 stroke-[2.25]" />
          </button>
        </div>
      </div>
    </div>
  );
});
