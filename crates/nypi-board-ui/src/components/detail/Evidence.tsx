// The worker's report.md beside the Evidence Manifest the harness drew from its session (decision
// D87): pointing at a `[tN]` in either lights it in both, and a citation that matches nothing is amber.
// report.md is Markdown throughout (lists, tables, links), its citations marks drawn inside it.
import clsx from "clsx";
import { ShieldCheck, TriangleAlert } from "lucide-react";
import { createContext, useContext, useMemo, useState } from "react";
import { Markdown } from "../Markdown";

export interface ManifestLine {
  ref: string | null;
  text: string;
  quote: string[];
  warning: boolean;
}

export function parseManifest(text: string): { title: string | null; lines: ManifestLine[] } {
  const lines: ManifestLine[] = [];
  let title: string | null = null;
  for (const raw of text.split("\n")) {
    const line = raw.trimEnd();
    if (!line.trim()) continue;
    if (line.startsWith("#")) {
      title = line.replace(/^#+\s*/, "");
      continue;
    }
    if (/^\s*>/.test(line) && lines.length) {
      lines[lines.length - 1].quote.push(line.replace(/^\s*>\s?/, ""));
      continue;
    }
    const entry = /^\s*-\s*\[(t\d+)\]\s*(.*)$/.exec(line);
    if (entry) {
      lines.push({ ref: entry[1], text: entry[2], quote: [], warning: /matches no tool result/.test(entry[2]) });
      continue;
    }
    lines.push({ ref: null, text: line.replace(/^\s*-\s*/, ""), quote: [], warning: /^WARNING/i.test(line.trim()) });
  }
  return { title, lines };
}

/** What a citation mark in report.md needs of the page: which one is lit, and how each was matched.
 * Given by context, so lighting one draws the marks again and never the Markdown around them. */
interface RefLight {
  hover: string | null;
  setHover: (id: string | null) => void;
  verified: ReadonlySet<string>;
  unknown: ReadonlySet<string>;
}

const RefLightContext = createContext<RefLight>({ hover: null, setHover: () => {}, verified: new Set(), unknown: new Set() });

/** A `[tN]` in report.md, as `Markdown` draws it: one component for the page's life. */
function ReportRef({ id }: { id: string }) {
  const { hover, setHover, verified, unknown } = useContext(RefLightContext);
  return <Ref id={id} active={hover === id} onHover={setHover} verified={verified.has(id)} unknown={unknown.has(id)} />;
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
        "mx-[1px] inline-flex cursor-default items-center rounded-sm px-1 font-mono text-2xs font-medium transition-colors",
        unknown ? "bg-warn/15 text-warn" : verified ? "bg-ok/10 text-ok" : "bg-ink/[0.06] text-ink-2",
        active && (unknown ? "ring-1 ring-warn" : "on-fill bg-accent ring-1 ring-accent"),
      )}
    >
      {id}
    </span>
  );
}

export function Evidence({ report, manifest, verifiedRefs, unknownRefs, uncheckedChange, stacked, manifestFirst }: {
  report: string | null | undefined;
  manifest: string | null | undefined;
  verifiedRefs: string[];
  unknownRefs: string[];
  uncheckedChange: boolean;
  /** One above the other however wide the window, as in the drawer. */
  stacked?: boolean;
  /** Show the Evidence Manifest above report.md (when opened from an Evidence chip). */
  manifestFirst?: boolean;
}) {
  const [hover, setHover] = useState<string | null>(null);
  const parsed = useMemo(() => parseManifest(manifest ?? ""), [manifest]);
  const verified = useMemo(() => new Set(verifiedRefs), [verifiedRefs]);
  const unknown = useMemo(() => new Set(unknownRefs), [unknownRefs]);
  const light = useMemo<RefLight>(() => ({ hover, setHover, verified, unknown }), [hover, verified, unknown]);

  const reportSection = (
    <section className="min-w-0 rounded-lg border bg-raised">
      <header className="flex items-center justify-between border-b px-4 py-2.5">
        <span className="text-xs font-semibold text-ink">report.md</span>
        <span className="text-2xs text-ink-3">由 Worker 撰写</span>
      </header>
      <div className="px-4 py-3.5">
        {report ? (
          <Markdown text={report} variant="ui" cite={ReportRef} />
        ) : (
          <p className="text-sm text-ink-3">未写 report.md，审核依据的是 Worker 的回复</p>
        )}
      </div>
    </section>
  );

  const manifestSection = (
    <section className="min-w-0 rounded-lg border bg-sunken/50">
      <header className="flex items-center justify-between border-b px-4 py-2.5">
        <span className="inline-flex items-center gap-1.5 text-xs font-semibold text-ink">
          <ShieldCheck className="h-3.5 w-3.5 text-ok" />
          Evidence Manifest
        </span>
        <span className="text-2xs text-ink-3">由 Harness 生成</span>
      </header>
      <ul className="space-y-1 px-2 py-2">
        {manifest ? (
          parsed.lines.map((line, i) => (
            <li
              key={i}
              onMouseEnter={() => line.ref && setHover(line.ref)}
              onMouseLeave={() => setHover(null)}
              className={clsx(
                "rounded-md px-2.5 py-1.5 text-xs leading-[1.55] transition-colors",
                line.ref && hover === line.ref && "bg-accent/[0.08]",
                line.warning ? "text-warn" : "text-ink-2",
              )}
            >
              <div className="flex gap-2">
                {line.ref && <Ref id={line.ref} active={hover === line.ref} onHover={setHover} verified={verified.has(line.ref)} unknown={unknown.has(line.ref)} />}
                <span className="min-w-0 break-words font-mono text-xs">{line.text}</span>
              </div>
              {line.quote.length > 0 && <p className="ml-[38px] mt-0.5 truncate text-sm text-ink-3">{line.quote.join(" ")}</p>}
            </li>
          ))
        ) : (
          <li className="px-2.5 py-2 text-sm text-ink-3">此任务没有生成 Manifest</li>
        )}
      </ul>
    </section>
  );

  return (
    <RefLightContext.Provider value={light}>
      <div className="space-y-4">
        {uncheckedChange && (
          <div className="flex gap-2.5 rounded-md border border-warn/25 bg-warn/[0.07] px-3.5 py-3 text-sm">
            <TriangleAlert className="mt-0.5 h-4 w-4 shrink-0 text-warn" />
            <p className="text-ink">
              <span className="font-medium">改动未经校验。</span><span className="text-ink-2">任务修改了文件并报告完成，但之后没有任何校验。</span>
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
