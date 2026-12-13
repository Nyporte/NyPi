// The small parts every view is built from: buttons that know they are busy, the two-step button,
// URL-driven tabs, designed empty states, skeletons, tags, meters, the copy button, and the room a
// windowed list keeps for the rows it does not draw.
import clsx from "clsx";
import { Check, Copy } from "lucide-react";
import { forwardRef, useEffect, useLayoutEffect, useRef, useState, type ButtonHTMLAttributes, type ReactNode } from "react";
import { useSearchParams } from "react-router-dom";
import type { Plane } from "@/api/types";
import { useBoard } from "@/store";
import { duration } from "@/lib/format";
import { tabOf } from "@/lib/routes";
import { useNowTick } from "@/lib/useApi";
import { PLANE, STATUS, type Status } from "@/lib/words";

type ButtonProps = Omit<ButtonHTMLAttributes<HTMLButtonElement>, "onClick"> & {
  /** May return a promise: the button is disabled until it settles. */
  onClick?: () => unknown;
  variant?: "default" | "primary" | "accent" | "quiet" | "danger";
  size?: "md" | "sm";
  icon?: boolean;
  busyLabel?: ReactNode;
};

export const Button = forwardRef<HTMLButtonElement, ButtonProps>(function Button({ onClick, variant = "default", size = "md", icon, busyLabel, className, disabled, children, ...rest }, ref) {
  const [busy, setBusy] = useState(false);
  const alive = useRef(true);
  useEffect(() => () => void (alive.current = false), []);
  return (
    <button
      ref={ref}
      type="button"
      {...rest}
      disabled={disabled || busy}
      aria-busy={busy || undefined}
      className={clsx(
        "btn",
        variant !== "default" && `btn-${variant}`,
        size === "sm" && "btn-sm",
        icon && "btn-icon",
        className,
      )}
      onClick={async () => {
        if (!onClick || busy) return;
        const result = onClick();
        if (result instanceof Promise) {
          setBusy(true);
          try {
            await result;
          } finally {
            if (alive.current) setBusy(false);
          }
        }
      }}
    >
      {busy && busyLabel ? busyLabel : children}
    </button>
  );
});

/** What a press of a two-step button does: the first arms it, the second (while armed) confirms and
 * disarms it. */
export function twoStepPress(armed: boolean): { armed: boolean; confirm: boolean } {
  return armed ? { armed: false, confirm: true } : { armed: true, confirm: false };
}

/** Room a windowed list keeps for the rows it does not draw (lib/windowing.ts). Its height is set on
 * the element itself, never written into the markup. */
export function RowGap({ px, as: Tag = "div" }: { px: number; as?: "div" | "li" }) {
  const ref = useRef<HTMLDivElement & HTMLLIElement>(null);
  useLayoutEffect(() => {
    if (ref.current) ref.current.style.height = `${px}px`;
  }, [px]);
  if (px <= 0) return null;
  return <Tag ref={ref} aria-hidden className="pointer-events-none" />;
}

/** A button that asks once more (Stop, Restore default): armed for four seconds, or until Escape. */
export function TwoStepButton({ onConfirm, children, armedLabel, size = "md", className, disabled, icon }: {
  onConfirm: () => unknown;
  children: ReactNode;
  armedLabel: ReactNode;
  size?: "md" | "sm";
  className?: string;
  disabled?: boolean;
  icon?: ReactNode;
}) {
  const [armed, setArmed] = useState(false);
  useEffect(() => {
    if (!armed) return;
    const timer = window.setTimeout(() => setArmed(false), 4000);
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && setArmed(false);
    window.addEventListener("keydown", onKey);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener("keydown", onKey);
    };
  }, [armed]);
  return (
    <Button
      size={size}
      variant={armed ? "default" : "danger"}
      className={clsx(armed && "btn-armed", className)}
      disabled={disabled}
      onClick={() => {
        const press = twoStepPress(armed);
        setArmed(press.armed);
        if (press.confirm) return onConfirm();
      }}
    >
      {icon}
      {armed ? armedLabel : children}
    </Button>
  );
}

export interface TabDef {
  id: string;
  label: ReactNode;
  count?: number | null;
}

/** The current `?tab=`, falling back to the first. */
export function useTab(tabs: TabDef[]): [string, (id: string) => void] {
  const [params, setParams] = useSearchParams();
  const current = tabOf(params.get("tab"), tabs.map((t) => t.id));
  const choose = (id: string) => {
    const next = new URLSearchParams();
    if (id !== tabs[0].id) next.set("tab", id);
    setParams(next);
  };
  return [current, choose];
}

export function Tabs({ tabs, current, onChange, className }: { tabs: TabDef[]; current: string; onChange: (id: string) => void; className?: string }) {
  return (
    <div role="tablist" className={clsx("tabs", className)}>
      {tabs.map((t) => (
        <button key={t.id} role="tab" type="button" aria-selected={t.id === current} className="tab" onClick={() => onChange(t.id)}>
          {t.label}
          {t.count ? <span className="num ml-1.5 text-2xs font-medium text-ink-3">{t.count}</span> : null}
        </button>
      ))}
    </div>
  );
}

/** A page's title, its one-line lede, and what sits beside them. */
export function PageHead({ title, lede, aside, children }: { title: ReactNode; lede?: ReactNode; aside?: ReactNode; children?: ReactNode }) {
  return (
    <header className="px-6 pt-8 md:px-10 md:pt-10">
      <div className="flex items-end justify-between gap-6">
        <div className="min-w-0">
          <h1 className="h-page">{title}</h1>
          {lede && <p className="mt-1.5 max-w-[64ch] text-balance text-md text-ink-2">{lede}</p>}
        </div>
        {aside && <div className="hidden shrink-0 items-center gap-2 md:flex">{aside}</div>}
      </div>
      {children && <div className="mt-6">{children}</div>}
    </header>
  );
}

/** A designed empty state: a quiet mark, a sentence, and what to do. */
export function Empty({ icon, title, children, className, compact }: { icon?: ReactNode; title: ReactNode; children?: ReactNode; className?: string; compact?: boolean }) {
  return (
    <div className={clsx("flex flex-col items-center text-center", compact ? "px-4 py-8" : "px-6 py-16", className)}>
      {icon && (
        <div className="mb-4 grid h-11 w-11 place-items-center rounded-md border bg-raised text-ink-3 shadow-soft [&>svg]:h-[19px] [&>svg]:w-[19px]">
          {icon}
        </div>
      )}
      <p className={clsx("display text-ink", compact ? "text-md" : "text-lg")}>{title}</p>
      {children && <div className="mt-1.5 max-w-[42ch] text-sm text-ink-3">{children}</div>}
    </div>
  );
}

export function Skeleton({ lines = 3, className }: { lines?: number; className?: string }) {
  return (
    <div className={clsx("space-y-3", className)} aria-busy="true" aria-label="加载中">
      {Array.from({ length: lines }, (_, i) => (
        <div key={i} className="skeleton h-3.5" style={{ width: `${[92, 76, 84, 60, 70][i % 5]}%` }} />
      ))}
    </div>
  );
}

/** What could not be read, and a way to try again. `compact` for a list or a pane, where a card
 * in the middle of the page would be too much; `stale` when what is shown is the last good answer
 * and only a refresh failed (a quiet line, not a card). */
export function ErrorNote({ error, onRetry, compact, stale }: { error: string; onRetry?: () => void; compact?: boolean; stale?: boolean }) {
  if (stale || compact) {
    return (
      <div role="alert" className={clsx("flex items-center gap-2 text-xs", stale ? "text-ink-3" : "rounded-md border bg-raised px-3 py-2 text-ink-2")}>
        <span className={clsx("dot shrink-0", stale ? "bg-warn" : "bg-err")} />
        <span className="min-w-0 flex-1 truncate" title={error}>
          {stale ? "刷新失败，显示的是上次结果" : `读取失败：${error}`}
        </span>
        {onRetry && (
          <button type="button" className="shrink-0 font-medium text-ink-2 hover:text-ink" onClick={onRetry}>
            重试
          </button>
        )}
      </div>
    );
  }
  return (
    <div className="mx-auto my-10 max-w-md rounded-lg border bg-raised p-5 text-center shadow-soft">
      <p className="h-card">读取失败</p>
      <p className="mt-1 text-sm text-ink-3">{error}</p>
      {onRetry && (
        <Button size="sm" className="mt-4" onClick={onRetry}>
          重试
        </Button>
      )}
    </div>
  );
}

export const PLANE_COLOR: Record<Plane, string> = {
  chat: "bg-chat",
  principal: "bg-principal",
  worker: "bg-worker",
  harness: "bg-harness",
};

const PLANE_TEXT: Record<Plane, string> = {
  chat: "text-chat",
  principal: "text-principal",
  worker: "text-worker",
  harness: "text-harness",
};

export function PlaneDot({ plane, className }: { plane: Plane; className?: string }) {
  return <span className={clsx("dot", PLANE_COLOR[plane], className)} aria-hidden />;
}

export function PlaneTag({ plane }: { plane: Plane }) {
  return (
    <span className={clsx("inline-flex items-center gap-1.5 text-xs font-medium", PLANE_TEXT[plane])}>
      <PlaneDot plane={plane} />
      {PLANE[plane]}
    </span>
  );
}

/** How each status is drawn; its word is `STATUS` (lib/words.ts), keyed the same way. */
const STATUS_TONE: Record<Status, string> = {
  ok: "tag-ok",
  done: "tag-ok",
  sent: "tag-ok",
  seen: "tag-ok",
  finished: "",
  running: "tag-accent",
  active: "tag-accent",
  waiting: "tag-warn",
  continuing: "tag-warn",
  blocked: "tag-warn",
  pending: "tag-warn",
  suspended: "tag-warn",
  stalled: "tag-warn",
  interrupted: "tag-warn",
  planned: "",
  queued: "",
  joined: "",
  error: "tag-err",
  failed: "tag-err",
  cancelled: "",
  stopped: "",
  other: "",
};

export function StatusTag({ status, className }: { status: Status; className?: string }) {
  return (
    <span className={clsx("tag", STATUS_TONE[status], className)}>
      {(status === "running" || status === "active") && <span className="dot breathe h-[5px] w-[5px] bg-current" />}
      {STATUS[status]}
    </span>
  );
}

/** A thin bar: how full something is. Amber past `warnAt`. */
export function Meter({ value, warnAt = 0.8, className, tone }: { value: number; warnAt?: number; className?: string; tone?: string }) {
  const v = Math.min(1, Math.max(0, value));
  return (
    <div className={clsx("h-[5px] overflow-hidden rounded-full bg-ink/[0.07]", className)} role="meter" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(v * 100)}>
      <div
        className={clsx("h-full rounded-full transition-[width] duration-700 ease-out", tone ?? (v >= warnAt ? "bg-warn" : "bg-accent"))}
        style={{ width: `${v * 100}%` }}
      />
    </div>
  );
}

export function CopyButton({ text, label = "复制", className }: { text: string | (() => string); label?: string; className?: string }) {
  const [done, setDone] = useState(false);
  useEffect(() => {
    if (!done) return;
    const t = window.setTimeout(() => setDone(false), 1400);
    return () => window.clearTimeout(t);
  }, [done]);
  return (
    <button
      type="button"
      className={clsx("inline-flex items-center gap-1 rounded-sm px-1.5 py-0.5 text-2xs font-medium text-ink-3 transition-colors hover:bg-ink/[0.05] hover:text-ink", className)}
      onClick={async () => {
        const value = typeof text === "function" ? text() : text;
        if (await copyText(value)) setDone(true);
        else useBoard.getState().toast(false, "浏览器不允许在此复制，请手动选中文本复制");
      }}
    >
      {done ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
      {done ? "已复制" : label}
    </button>
  );
}

/** Put `value` on the clipboard. Over plain http (a phone on the network link) the clipboard API is
 * missing, so the old way is tried too. */
export async function copyText(value: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(value);
    return true;
  } catch {
    const area = document.createElement("textarea");
    area.value = value;
    area.setAttribute("readonly", "");
    area.style.position = "fixed";
    area.style.opacity = "0";
    document.body.appendChild(area);
    area.select();
    try {
      return document.execCommand("copy");
    } catch {
      return false;
    } finally {
      area.remove();
    }
  }
}

/** A section title inside a page. */
export function SectionTitle({ children, aside, className }: { children: ReactNode; aside?: ReactNode; className?: string }) {
  return (
    <div className={clsx("mb-3 flex items-baseline justify-between gap-4", className)}>
      <h2 className="text-sm font-semibold tracking-[-0.005em] text-ink">{children}</h2>
      {aside && <div className="text-xs text-ink-3">{aside}</div>}
    </div>
  );
}

/** A labelled block of technical text (arguments, output) on a soft code surface. */
export function CodeBlock({ label, text, className, maxHeight = 320, tone }: { label?: ReactNode; text: string; className?: string; maxHeight?: number; tone?: "err" }) {
  if (!text) return null;
  return (
    <div className={clsx("group", className)}>
      {label && (
        <div className="mb-1 flex items-center justify-between">
          <span className="label">{label}</span>
          <CopyButton text={text} className="opacity-0 transition-opacity focus:opacity-100 group-hover:opacity-100 hover-none:opacity-100" />
        </div>
      )}
      <pre
        className={clsx("code-surface overflow-auto whitespace-pre-wrap break-words px-3 py-2.5", tone === "err" && "border-err/25 text-err")}
        style={{ maxHeight }}
      >
        {text}
      </pre>
    </div>
  );
}

export function Spinner({ className }: { className?: string }) {
  return <span className={clsx("spinner h-3.5 w-3.5", className)} aria-hidden />;
}

/** How long since `from`, ticking each second: the only part of a card drawn again each tick. */
export function Since({ from, className }: { from: string | number; className?: string }) {
  const now = useNowTick(1000);
  const start = typeof from === "number" ? from : Date.parse(from);
  if (!Number.isFinite(start)) return null;
  return <span className={className}>{duration(Math.max(0, now - start))}</span>;
}
