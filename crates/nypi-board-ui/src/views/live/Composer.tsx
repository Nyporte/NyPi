// The box to talk to Lucia: Enter sends (never while an input method is choosing), Shift+Enter is
// a new line, a failed send puts the words back. "Anywhere" chooses where the user speaks from.
// It is the first <textarea> on the page, which NyPi.app's New Message focuses.
import clsx from "clsx";
import { AnimatePresence, motion } from "framer-motion";
import { ArrowUp, Check, ChevronDown, MapPin, Monitor, Square } from "lucide-react";
import { forwardRef, useEffect, useImperativeHandle, useLayoutEffect, useRef, useState } from "react";
import { act } from "@/api/client";
import { chatProcess } from "@/lib/derive";
import { isSendKey } from "@/lib/keys";
import { placeLabel, recentSpots } from "@/lib/places";
import { useBoard } from "@/store";
import { TwoStepButton } from "@/components/ui";

export interface Pending {
  text: string;
  place: string | null;
  /** The newest user turn id when sent; clears once a newer user turn arrives (safe past the 200-turn window). */
  lastUserTurnId: string | null;
}

export interface ComposerHandle {
  fill(text: string): void;
}

function fit(area: HTMLTextAreaElement | null) {
  if (!area) return;
  area.style.height = "0px";
  area.style.height = `${Math.min(area.scrollHeight, Math.round(window.innerHeight * 0.38))}px`;
}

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
  const Option = ({ on, onClick, children }: { on: boolean; onClick: () => void; children: React.ReactNode }) => (
    <button type="button" onClick={onClick} className={clsx("flex w-full items-center gap-2 rounded-[8px] px-2.5 py-1.5 text-left text-sm transition-colors", on ? "bg-ink/[0.06] text-ink" : "text-ink-2 hover:bg-ink/[0.04]")}>
      <span className="flex-1 truncate">{children}</span>
      {on && <Check className="h-3.5 w-3.5 text-accent" />}
    </button>
  );
  return (
    <motion.div
      ref={ref}
      role="dialog"
      aria-label="Where you speak from"
      initial={{ opacity: 0, y: 6, scale: 0.98 }}
      animate={{ opacity: 1, y: 0, scale: 1 }}
      exit={{ opacity: 0, y: 4, scale: 0.98, transition: { duration: 0.14 } }}
      transition={{ type: "spring", stiffness: 500, damping: 36 }}
      className="absolute bottom-full left-0 z-20 mb-2 w-[300px] origin-bottom-left rounded-[14px] border bg-raised p-2 shadow-float"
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
        <input ref={field} className="field mt-1 h-8 font-mono text-[12.5px]" placeholder="~/projects/site" value={folder} onChange={(e) => setFolder(e.target.value)} />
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
    </motion.div>
  );
}

export const Composer = forwardRef<ComposerHandle, { onSent: (p: Pending) => void; onFailed: () => void; className?: string }>(function Composer({ onSent, onFailed, className }, handle) {
  const area = useRef<HTMLTextAreaElement>(null);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [picking, setPicking] = useState(false);
  const [device, setDevice] = useState<string | null>(null);
  const [folder, setFolder] = useState("");
  const answering = useBoard((s) => chatProcess(s.now));
  const chatOn = useBoard((s) => !!s.now?.planes?.chat.on);
  useLayoutEffect(() => fit(area.current), [text]);
  useImperativeHandle(handle, () => ({
    fill(t: string) {
      setText(t);
      window.setTimeout(() => area.current?.focus(), 0);
    },
  }));
  const place = placeLabel(device, folder);

  const send = async () => {
    const said = text.trim();
    if (!said || busy) return;
    setBusy(true);
    const userTurns = useBoard.getState().chat?.turns.filter((t) => t.origin === "userSay") ?? [];
    const lastUserTurnId = userTurns[userTurns.length - 1]?.turnId ?? null;
    onSent({ text: said, place, lastUserTurnId });
    setText("");
    area.current?.focus();
    const f = folder.trim();
    const result = await act({ action: "say", text: said, ...(device ? { device } : {}), ...(f ? { folder: f } : {}) }, { quiet: true });
    setBusy(false);
    if (!result.ok || !chatOn) onFailed();
    // The words go back into the box, unless something new was typed meanwhile.
    if (!result.ok) setText((now) => (now.trim() ? now : said));
  };

  return (
    <div className={clsx("relative", className)}>
      <AnimatePresence>{picking && <PlacePicker device={device} folder={folder} setDevice={setDevice} setFolder={setFolder} onClose={() => setPicking(false)} />}</AnimatePresence>
      <div className="rounded-[20px] border bg-raised shadow-lift transition-shadow focus-within:shadow-float">
        <textarea
          ref={area}
          data-composer
          rows={1}
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (isSendKey(e)) {
              e.preventDefault();
              void send();
            }
          }}
          placeholder="Message Lucia"
          aria-label="Message Lucia"
          className="block max-h-[38vh] w-full resize-none bg-transparent px-4 pb-1 pt-3.5 text-[15.5px] leading-[1.5] text-ink outline-none placeholder:text-ink-3"
        />
        <div className="flex items-center gap-1.5 px-2.5 pb-2.5 pt-1">
          <button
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
            <TwoStepButton size="sm" icon={<Square className="h-3 w-3" />} armedLabel="Stop it?" onConfirm={() => act({ action: "stop", process: answering.id }, { done: "Stopped" })}>
              Stop
            </TwoStepButton>
          )}
          <button
            type="button"
            onClick={send}
            disabled={!text.trim() || busy}
            aria-label="Send"
            className="grid h-8 w-8 place-items-center rounded-full bg-ink text-canvas transition-all duration-200 hover:bg-ink/85 active:scale-95 disabled:bg-ink/[0.12] disabled:text-ink-3"
          >
            <ArrowUp className="h-4 w-4 stroke-[2.25]" />
          </button>
        </div>
      </div>
    </div>
  );
});
