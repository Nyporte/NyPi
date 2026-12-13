// A task's 执行报告 (the worker's report.md) beside its 核验记录, the evidence the harness drew
// from the task's session (decisions D87, D159): pointing at a `[tN]` in either lights it in both,
// and a citation that matches nothing is amber. The report is Markdown throughout, its citations
// marks drawn inside it. Each cited step comes typed from the board and is drawn as one line (what
// it did, its call in a line, how it went), opened in place for what it was given and what came
// back: nothing here is parsed out of the text the Principal reads. Which `[tN]` is pointed at is kept
// outside React's state (`hoverStore`): pointing at one draws again only the marks and rows of that
// `[tN]` and of the one before, never the report's Markdown or the rest of the list.
import clsx from "clsx";
import { ChevronRight, ShieldCheck, TriangleAlert } from "lucide-react";
import { createContext, useContext, useMemo, useState, useSyncExternalStore } from "react";
import type { EvidenceAction, EvidenceEntry, EvidenceManifest } from "@/api/types";
import { duration } from "@/lib/format";
import { EVIDENCE, EVIDENCE_ACTION, EVIDENCE_SOURCE, REPORT, REPORT_SOURCE } from "@/lib/words";
import { Markdown } from "../Markdown";

/** Which `[tN]` is pointed at, held outside React: each mark and row asks only whether it is the one
 * (`useLit`), so a change draws again only those whose answer changed. */
export interface HoverStore {
  get(): string | null;
  set(id: string | null): void;
  subscribe(listener: () => void): () => void;
}

export function hoverStore(): HoverStore {
  let current: string | null = null;
  const listeners = new Set<() => void>();
  return {
    get: () => current,
    set(id) {
      if (id === current) return;
      current = id;
      for (const listener of listeners) listener();
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

/** What a citation mark needs of the page: where the pointed-at `[tN]` is kept, and how each was
 * matched. The same object for an Evidence's life while its refs do not change, so pointing at a
 * mark never draws the Markdown around it. */
interface RefLight {
  hover: HoverStore;
  verified: ReadonlySet<string>;
  unknown: ReadonlySet<string>;
}

const RefLightContext = createContext<RefLight>({ hover: hoverStore(), verified: new Set(), unknown: new Set() });

/** Whether `id` is the `[tN]` pointed at; nothing is pointed at in a page drawn on the server. */
function useLit(id: string): boolean {
  const { hover } = useContext(RefLightContext);
  return useSyncExternalStore(hover.subscribe, () => hover.get() === id, () => false);
}

/** A `[tN]` mark wherever it stands, inline in the report (as `Markdown` draws it: one component
 * for the page's life) or at the head of a row, where it never shrinks, so a long line beside it can
 * only wrap or be cut, never run over it. */
function LitRef({ id }: { id: string }) {
  const { hover, verified, unknown } = useContext(RefLightContext);
  const active = useLit(id);
  return <Ref id={id} active={active} onHover={hover.set} verified={verified.has(id)} unknown={unknown.has(id)} />;
}

function Ref({ id, active, onHover, verified, unknown }: { id: string; active: boolean; onHover: (id: string | null) => void; verified: boolean; unknown: boolean }) {
  return (
    <span
      onMouseEnter={() => onHover(id)}
      onMouseLeave={() => onHover(null)}
      onFocus={() => onHover(id)}
      onBlur={() => onHover(null)}
      tabIndex={0}
      className={clsx(
        "mx-[1px] inline-flex shrink-0 cursor-default items-center rounded-sm px-1 font-mono text-2xs font-medium transition-colors",
        unknown ? "bg-warn/15 text-warn" : verified ? "bg-ok/10 text-ok" : "bg-ink/[0.06] text-ink-2",
        active && (unknown ? "ring-1 ring-warn" : "on-fill bg-accent ring-1 ring-accent"),
      )}
    >
      {id}
    </span>
  );
}

/** What changes what is there: a file written, edited, deleted, or moved, or a command run. */
const CHANGES: ReadonlySet<EvidenceAction> = new Set<EvidenceAction>(["write", "edit", "delete", "move", "command"]);

type Filter = "all" | "changes" | "faults";
const FILTERS: [Filter, string][] = [
  ["all", "全部"],
  ["changes", "改动"],
  ["faults", "异常"],
];
/** Past this many rows the list offers its filters. */
const FILTER_FROM = 6;

/** One cited step: a line that opens in place. */
function EntryRow({ entry, open, onToggle }: { entry: EvidenceEntry; open: boolean; onToggle: () => void }) {
  const { hover } = useContext(RefLightContext);
  const lit = useLit(entry.reference);
  return (
    <li
      onMouseEnter={() => hover.set(entry.reference)}
      onMouseLeave={() => hover.set(null)}
      className={clsx("rounded-md transition-colors", lit ? "bg-accent/[0.08]" : open && "bg-ink/[0.03]")}
    >
      <div className="flex min-w-0 items-start gap-1.5 px-2 py-1.5">
        <span className="flex h-5 w-10 shrink-0 items-center">
          <LitRef id={entry.reference} />
        </span>
        <button
          type="button"
          aria-expanded={open}
          onClick={onToggle}
          className="flex min-w-0 flex-1 items-start gap-1.5 rounded-sm text-left focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-accent"
        >
          <span className="h-5 shrink-0 rounded-sm bg-ink/[0.05] px-1.5 text-2xs leading-5 text-ink-2">{EVIDENCE_ACTION[entry.action]}</span>
          <span className={clsx("min-w-0 flex-1 truncate font-mono text-xs leading-5", entry.ok ? "text-ink-2" : "text-warn")} title={entry.headline}>
            {entry.headline}
          </span>
          <span className={clsx("num h-5 shrink-0 whitespace-nowrap text-2xs leading-5", entry.ok ? "text-ok" : "text-warn")}>
            {entry.ok ? `✓${entry.durationMs !== null ? ` ${duration(entry.durationMs)}` : ""}` : "✗ 失败"}
          </span>
          <ChevronRight className={clsx("mt-1 h-3 w-3 shrink-0 text-ink-3 transition-transform", open && "rotate-90")} />
        </button>
      </div>
      {open && <EntryDetail entry={entry} />}
    </li>
  );
}

/** What a step was given and what came back, whole as far as the board sends it. */
function EntryDetail({ entry }: { entry: EvidenceEntry }) {
  const box = "max-h-60 overflow-auto rounded-md border bg-raised px-2.5 py-2 font-mono text-2xs leading-[1.6] text-ink-2 whitespace-pre-wrap [overflow-wrap:anywhere]";
  return (
    <div className="space-y-2 px-2 pb-2.5 pl-[3.4rem]">
      <p className="text-2xs text-ink-3 [overflow-wrap:anywhere]">
        <span className="font-mono">{entry.tool}</span>
        {entry.device && <span> · 在 {entry.device} 上</span>}
        {entry.durationMs !== null && <span> · {duration(entry.durationMs)}</span>}
      </p>
      {entry.call && (
        <div>
          <p className="mb-1 text-2xs font-medium text-ink-3">调用</p>
          <pre className={box}>{entry.call}</pre>
        </div>
      )}
      <div>
        <p className="mb-1 text-2xs font-medium text-ink-3">输出</p>
        {entry.output ? <pre className={clsx(box, !entry.ok && "text-warn")}>{entry.output}</pre> : <p className="text-2xs text-ink-3">无输出</p>}
      </div>
    </div>
  );
}

/** A cited `[tN]` no step of the task has. */
function UnknownRow({ id }: { id: string }) {
  const { hover } = useContext(RefLightContext);
  const lit = useLit(id);
  return (
    <li onMouseEnter={() => hover.set(id)} onMouseLeave={() => hover.set(null)} className={clsx("rounded-md transition-colors", lit && "bg-warn/[0.08]")}>
      <div className="flex min-w-0 items-start gap-1.5 px-2 py-1.5 text-warn">
        <span className="flex h-5 w-10 shrink-0 items-center">
          <LitRef id={id} />
        </span>
        <TriangleAlert className="mt-1 h-3 w-3 shrink-0" />
        <span className="min-w-0 flex-1 text-xs leading-5">无对应的工具调用，这条说法未经核实</span>
      </div>
    </li>
  );
}

function Count({ n, label, warn }: { n: number; label: string; warn?: boolean }) {
  return (
    <span className={clsx("inline-flex items-baseline gap-1 whitespace-nowrap", warn ? "text-warn" : "text-ink-3")}>
      <span className={clsx("num font-medium", warn ? "text-warn" : "text-ink")}>{n}</span>
      {label}
    </span>
  );
}

function ManifestBody({ manifest, unknownRefs }: { manifest: EvidenceManifest; unknownRefs: string[] }) {
  const [filter, setFilter] = useState<Filter>("all");
  const [opened, setOpened] = useState<ReadonlySet<string>>(new Set());
  const failed = manifest.entries.filter((e) => !e.ok).length;
  const rows = manifest.entries.length + unknownRefs.length;
  const shown = manifest.entries.filter((e) => (filter === "changes" ? CHANGES.has(e.action) : filter === "faults" ? !e.ok : true));
  const toggle = (ref: string) =>
    setOpened((was) => {
      const next = new Set(was);
      if (!next.delete(ref)) next.add(ref);
      return next;
    });

  // No check counts are known for a session the harness could not inspect.
  if (manifest.oversizedSessionBytes) return <p className="p-4 text-sm text-warn">会话文件超过 256 MiB，未能核验（{manifest.oversizedSessionBytes} 字节）。</p>;

  return (
    <>
      <div className="space-y-1.5 border-b px-4 py-2.5 text-2xs">
        <div className="flex flex-wrap gap-x-3 gap-y-1">
          <Count n={manifest.entries.length} label="项引用已核对" />
          <Count n={manifest.fileChanges} label={`次文件改动 · 本轮共 ${manifest.runSteps} 步`} />
          {failed > 0 && <Count n={failed} label="步失败" warn />}
          {unknownRefs.length > 0 && <Count n={unknownRefs.length} label="处引用无对应" warn />}
        </div>
        {manifest.lastChange && (
          <p className={clsx("flex flex-wrap items-center gap-x-1 gap-y-0.5", manifest.checkedAfter ? "text-ink-3" : "text-warn")}>
            最后一次改动
            <LitRef id={manifest.lastChange} />
            {manifest.checkedAfter ? (
              <>
                之后由
                <LitRef id={manifest.checkedAfter} />
                校验
              </>
            ) : (
              "之后没有任何校验"
            )}
          </p>
        )}
      </div>
      {rows > FILTER_FROM && (
        <div className="flex gap-1 px-4 pt-2.5" role="group" aria-label="筛选核验记录">
          {FILTERS.map(([id, label]) => (
            <button
              key={id}
              type="button"
              aria-pressed={filter === id}
              onClick={() => setFilter(id)}
              className={clsx(
                "rounded-full px-2.5 py-0.5 text-2xs font-medium transition-colors",
                filter === id ? "on-fill bg-accent" : "bg-ink/[0.05] text-ink-2 hover:bg-ink/[0.09] hover:text-ink",
              )}
            >
              {label}
            </button>
          ))}
        </div>
      )}
      <ul className="space-y-0.5 px-2 py-2">
        {shown.map((entry) => (
          <EntryRow key={entry.reference} entry={entry} open={opened.has(entry.reference)} onToggle={() => toggle(entry.reference)} />
        ))}
        {filter !== "changes" && unknownRefs.map((id) => <UnknownRow key={id} id={id} />)}
        {rows === 0 && <li className="px-2.5 py-2 text-sm text-ink-3">执行报告没有引用任何工具调用</li>}
        {rows > 0 && shown.length === 0 && (filter === "changes" || unknownRefs.length === 0) && (
          <li className="px-2.5 py-2 text-sm text-ink-3">没有符合的记录</li>
        )}
      </ul>
    </>
  );
}

export function Evidence({ report, manifest, verifiedRefs, unknownRefs, uncheckedChange, stacked, manifestFirst }: {
  report: string | null | undefined;
  manifest: EvidenceManifest | null | undefined;
  verifiedRefs: string[];
  unknownRefs: string[];
  uncheckedChange: boolean;
  /** One above the other however wide the window, as in the drawer. */
  stacked?: boolean;
  /** Show the 核验记录 above the report (when opened from an evidence chip). */
  manifestFirst?: boolean;
}) {
  const [hover] = useState(hoverStore);
  const verified = useMemo(() => new Set(verifiedRefs), [verifiedRefs]);
  const unknown = useMemo(() => new Set(unknownRefs), [unknownRefs]);
  const light = useMemo<RefLight>(() => ({ hover, verified, unknown }), [hover, verified, unknown]);

  const reportSection = (
    <section className="min-w-0 rounded-lg border bg-raised">
      <header className="flex items-center justify-between gap-3 border-b px-4 py-2.5">
        <span className="text-xs font-semibold text-ink">{REPORT}</span>
        <span className="text-2xs text-ink-3">{REPORT_SOURCE}</span>
      </header>
      <div className="min-w-0 px-4 py-3.5 [overflow-wrap:anywhere]">
        {report ? <Markdown text={report} variant="ui" cite={LitRef} /> : <p className="text-sm text-ink-3">任务没有写执行报告，审核依据的是它的最终回复</p>}
      </div>
    </section>
  );

  const manifestSection = (
    <section className="min-w-0 rounded-lg border bg-sunken/50">
      <header className="flex items-center justify-between gap-3 border-b px-4 py-2.5">
        <span className="inline-flex items-center gap-1.5 text-xs font-semibold text-ink">
          <ShieldCheck className="h-3.5 w-3.5 text-ok" />
          {EVIDENCE}
        </span>
        <span className="text-2xs text-ink-3">{EVIDENCE_SOURCE}</span>
      </header>
      {manifest ? <ManifestBody manifest={manifest} unknownRefs={unknownRefs} /> : <p className="px-4 py-3 text-sm text-ink-3">此任务没有核验记录</p>}
    </section>
  );

  return (
    <RefLightContext.Provider value={light}>
      <div className="space-y-4">
        {uncheckedChange && (
          <div className="flex gap-2.5 rounded-md border border-warn/25 bg-warn/[0.07] px-3.5 py-3 text-sm">
            <TriangleAlert className="mt-0.5 h-4 w-4 shrink-0 text-warn" />
            <p className="text-ink">
              <span className="font-medium">改动未经校验。</span>
              <span className="text-ink-2">任务修改了文件并报告完成，但之后没有任何校验。</span>
            </p>
          </div>
        )}
        <div className={clsx("grid gap-4", !stacked && "xl:grid-cols-2")}>
          {manifestFirst ? (
            <>
              {manifestSection}
              {reportSection}
            </>
          ) : (
            <>
              {reportSection}
              {manifestSection}
            </>
          )}
        </div>
        {(verifiedRefs.length > 0 || unknownRefs.length > 0) && (
          <p className="text-xs text-ink-3">
            {verifiedRefs.length} 处引用对应到工具调用
            {unknownRefs.length > 0 && <span className="text-warn"> · {unknownRefs.join(", ")} 无对应</span>}
          </p>
        )}
      </div>
    </RefLightContext.Provider>
  );
}
