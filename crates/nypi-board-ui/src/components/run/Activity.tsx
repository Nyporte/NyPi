// What a run is producing this moment, in one box of fixed height shared by Worker and Principal
// cards: the running command's output, else the words being written, else the thinking. The card
// keeps its height while text streams in and while one kind gives way to another; between them the
// box keeps the last it showed, quieter, rather than closing.
import clsx from "clsx";
import { useLayoutEffect, useRef } from "react";
import { tailOf } from "@/lib/format";

type Shown = { kind: "output" | "writing" | "thinking"; text: string };

/** A box that shows the end of what it holds once it overflows, and its start until then; the
 * fade at its top shows only when something is cut off above. A reader who scrolled up to read
 * (where the box scrolls) is left there. */
function Follow({ children, scrolls, className }: { children: React.ReactNode; scrolls?: boolean; className?: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const following = useRef(true);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    if (following.current) el.scrollTop = el.scrollHeight;
    el.dataset.over = String(el.scrollTop > 0);
  });
  return (
    <div
      ref={ref}
      onScroll={(e) => {
        const el = e.currentTarget;
        following.current = el.scrollHeight - el.scrollTop - el.clientHeight < 8;
        el.dataset.over = String(el.scrollTop > 0);
      }}
      className={clsx("fade-top h-full", scrolls ? "overflow-y-auto" : "overflow-hidden", className)}
    >
      {children}
    </div>
  );
}

/** `code` spans as code, the rest as it is: a preview, not a whole Markdown parse at each word. */
function Inline({ text }: { text: string }) {
  const parts = text.replace(/\*\*/g, "").split("`");
  return (
    <>
      {parts.map((part, i) =>
        i % 2 === 1 && i < parts.length - 1 ? (
          <code key={i} className="rounded-xs bg-ink/[0.06] px-1 font-mono text-[0.84em] not-italic text-ink-2">
            {part}
          </code>
        ) : (
          part
        ),
      )}
    </>
  );
}

export function Activity({ output, writing, thinking, large }: { output?: string; writing?: string; thinking?: string; large?: boolean }) {
  const now: Shown | null = output ? { kind: "output", text: output } : writing ? { kind: "writing", text: writing } : thinking ? { kind: "thinking", text: thinking } : null;
  const last = useRef<Shown | null>(null);
  if (now) last.current = now;
  const shown = now ?? last.current;
  return (
    <div
      className={clsx(
        "overflow-hidden rounded-md transition-opacity duration-300",
        large ? "h-[8.5rem]" : "h-[7rem]",
        shown?.kind === "output" && "border bg-code [--veil:var(--code)]",
        !now && "opacity-60",
      )}
      aria-live="off"
    >
      {!shown ? (
        <p className="font-serif text-base italic text-ink-3">Waiting for the model…</p>
      ) : shown.kind === "output" ? (
        <Follow scrolls className="px-3 py-2.5">
          <pre className="whitespace-pre-wrap break-words font-mono text-xs leading-[1.6] text-ink-2">{shown.text}</pre>
        </Follow>
      ) : (
        <Follow className="py-2.5 [--veil:var(--raised)]">
          <p className={clsx("font-serif leading-relaxed", shown.kind === "thinking" ? "text-base italic text-ink-2" : "text-base text-ink")}>
            <Inline text={tailOf(shown.text, 480)} />
          </p>
        </Follow>
      )}
    </div>
  );
}
