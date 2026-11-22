// Pieces the inspectors share: a titled block, a tool call that opens to its input and output, a
// reasoning block, and the usage of a model call.
import clsx from "clsx";
import { AnimatePresence, motion } from "framer-motion";
import { ChevronRight, CircleAlert, Clock } from "lucide-react";
import { useState, type ReactNode } from "react";
import { cacheHit, cost, duration, pct, tokens } from "@/lib/format";
import { CodeBlock } from "../ui";

export function Block({ title, aside, children, className }: { title: ReactNode; aside?: ReactNode; children: ReactNode; className?: string }) {
  return (
    <section className={clsx("py-4", className)}>
      <div className="mb-2.5 flex items-baseline justify-between gap-3">
        <h3 className="label">{title}</h3>
        {aside && <div className="text-2xs text-ink-3">{aside}</div>}
      </div>
      {children}
    </section>
  );
}

export function Reveal({ open, children }: { open: boolean; children: ReactNode }) {
  return (
    <AnimatePresence initial={false}>
      {open && (
        <motion.div
          initial={{ height: 0, opacity: 0 }}
          animate={{ height: "auto", opacity: 1 }}
          exit={{ height: 0, opacity: 0 }}
          transition={{ duration: 0.26, ease: [0.22, 1, 0.36, 1] }}
          className="overflow-hidden"
        >
          {children}
        </motion.div>
      )}
    </AnimatePresence>
  );
}

/** One tool call: its name and summary on a line; its arguments and output a click away. */
export function ToolRow({ name, summary, args, output, ms, error, timedOut, device, refId, defaultOpen, highlight }: {
  name: string;
  summary?: string;
  args?: string;
  output?: string | null;
  ms?: number | null;
  error?: boolean;
  timedOut?: boolean;
  device?: string | null;
  refId?: string | null;
  defaultOpen?: boolean;
  highlight?: boolean;
}) {
  const [open, setOpen] = useState(!!defaultOpen);
  return (
    <div
      id={refId ? `step-${refId}` : undefined}
      className={clsx("rounded-[10px] border transition-colors", highlight ? "border-accent/40 bg-accent/[0.05]" : "bg-raised", open && "shadow-soft")}
    >
      <button type="button" onClick={() => setOpen((o) => !o)} className="flex w-full items-center gap-2 px-3 py-2 text-left">
        <ChevronRight className={clsx("h-3.5 w-3.5 shrink-0 text-ink-3 transition-transform duration-200", open && "rotate-90")} />
        {refId && <span className="num shrink-0 font-mono text-2xs text-ink-3">{refId}</span>}
        <span className="shrink-0 font-mono text-[12px] font-medium text-ink">{name}</span>
        {summary && <span className="truncate text-xs text-ink-3">{summary}</span>}
        <span className="flex-1" />
        {device && <span className="tag shrink-0">{device}</span>}
        {timedOut && (
          <span className="tag tag-warn shrink-0">
            <Clock className="h-3 w-3" />
            Timed out
          </span>
        )}
        {error && !timedOut && (
          <span className="tag tag-err shrink-0">
            <CircleAlert className="h-3 w-3" />
            Error
          </span>
        )}
        {ms != null && <span className="num shrink-0 text-2xs text-ink-3">{duration(ms)}</span>}
      </button>
      <Reveal open={open}>
        <div className="space-y-3 border-t px-3 pb-3 pt-3">
          {args && args !== "{}" && <CodeBlock label="Arguments" text={args} maxHeight={220} />}
          {output != null && output !== "" ? (
            <CodeBlock label="Output" text={output} tone={error ? "err" : undefined} maxHeight={320} />
          ) : (
            <p className="text-xs text-ink-3">No output was kept.</p>
          )}
        </div>
      </Reveal>
    </div>
  );
}

/** What the model thought, in a quieter serif, folded when long. */
export function Thinking({ text, live }: { text: string; live?: boolean }) {
  const [open, setOpen] = useState(false);
  if (!text.trim()) return null;
  const long = text.length > 320;
  return (
    <div className="relative">
      <p
        className={clsx(
          "whitespace-pre-wrap font-serif text-[15px] italic leading-[1.6] text-ink-2",
          long && !open && "line-clamp-4",
          live && "caret",
        )}
      >
        {text}
      </p>
      {long && (
        <button type="button" className="mt-1 text-xs font-medium text-ink-3 hover:text-ink" onClick={() => setOpen((o) => !o)}>
          {open ? "Show less" : "Show all"}
        </button>
      )}
    </div>
  );
}

/** A model call's spending, split the way the provider bills it. */
export function UsageGrid({ model, ms, input, cacheRead, cacheWrite, output, dollars }: {
  model?: string;
  ms?: number;
  input: number;
  cacheRead: number;
  cacheWrite: number;
  output: number;
  dollars: number;
}) {
  const hit = cacheHit(input, cacheRead);
  const cells: [string, string, string?][] = [
    ["Input", tokens(input)],
    ["Cache read", tokens(cacheRead)],
    ["Cache write", tokens(cacheWrite)],
    ["Output", tokens(output)],
    ["Cache Hit", pct(hit), hit != null && hit < 50 ? "text-warn" : undefined],
    ["Cost", cost(dollars)],
  ];
  return (
    <div>
      {(model || ms) && (
        <div className="mb-2 flex items-center gap-2 text-xs text-ink-3">
          {model && <span className="font-mono text-ink-2">{model}</span>}
          {ms ? <span className="num">· {duration(ms)}</span> : null}
        </div>
      )}
      <dl className="grid grid-cols-3 gap-px overflow-hidden rounded-[10px] border bg-ink/[0.06]">
        {cells.map(([k, v, tone]) => (
          <div key={k} className="bg-raised px-3 py-2">
            <dt className="text-2xs text-ink-3">{k}</dt>
            <dd className={clsx("num mt-0.5 text-sm font-medium", tone ?? "text-ink")}>{v}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

/** A small key–value grid. */
export function Facts({ items }: { items: [string, ReactNode][] }) {
  return (
    <dl className="grid grid-cols-2 gap-x-4 gap-y-3">
      {items.map(([k, v]) => (
        <div key={k} className="min-w-0">
          <dt className="text-2xs text-ink-3">{k}</dt>
          <dd className="num mt-0.5 truncate text-sm text-ink">{v}</dd>
        </div>
      ))}
    </dl>
  );
}
