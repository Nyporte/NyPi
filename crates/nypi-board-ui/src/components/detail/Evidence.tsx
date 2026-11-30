// The worker's report.md beside the Evidence Manifest the harness drew from its session (decision
// D87): pointing at a `[tN]` in either lights it in both, and a citation that matches nothing is amber.
import clsx from "clsx";
import { ShieldCheck, TriangleAlert } from "lucide-react";
import { useMemo, useState } from "react";
import { splitRefs } from "@/lib/refs";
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
  const verified = new Set(verifiedRefs);
  const unknown = new Set(unknownRefs);
  // The report keeps its Markdown; its citations become marks a pointer can light.
  const reportBlocks = useMemo(() => (report ?? "").split(/\n{2,}/), [report]);

  const reportSection = (
    <section className="min-w-0 rounded-lg border bg-raised">
      <header className="flex items-center justify-between border-b px-4 py-2.5">
        <span className="text-xs font-semibold text-ink">report.md</span>
        <span className="text-2xs text-ink-3">written by the worker</span>
      </header>
      <div className="space-y-3 px-4 py-3.5">
        {report ? (
          reportBlocks.map((block, i) =>
            /\[t\d+\]/.test(block) && !block.trimStart().startsWith("#") && !block.includes("```") ? (
              <p key={i} className="text-sm leading-[1.7] text-ink">
                {splitRefs(block).map((part, j) =>
                  part.ref ? (
                    <Ref key={j} id={part.ref} active={hover === part.ref} onHover={setHover} verified={verified.has(part.ref)} unknown={unknown.has(part.ref)} />
                  ) : (
                    <InlineMd key={j} text={part.text} />
                  ),
                )}
              </p>
            ) : (
              <Markdown key={i} text={block} variant="ui" />
            ),
          )
        ) : (
          <p className="text-sm text-ink-3">No report.md was written; the review read the worker's reply.</p>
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
        <span className="text-2xs text-ink-3">drawn by the harness</span>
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
              {line.quote.length > 0 && <p className="ml-[38px] mt-0.5 truncate font-serif text-sm italic text-ink-3">{line.quote.join(" ")}</p>}
            </li>
          ))
        ) : (
          <li className="px-2.5 py-2 text-sm text-ink-3">No manifest was drawn for this task.</li>
        )}
      </ul>
    </section>
  );

  return (
    <div className="space-y-4">
      {uncheckedChange && (
        <div className="flex gap-2.5 rounded-md border border-warn/25 bg-warn/[0.07] px-3.5 py-3 text-sm">
          <TriangleAlert className="mt-0.5 h-4 w-4 shrink-0 text-warn" />
          <p className="text-ink">
            <span className="font-medium">Unchecked change.</span> <span className="text-ink-2">The task changed a file and reported Done with nothing checking it afterwards.</span>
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
          {verifiedRefs.length} citation{verifiedRefs.length === 1 ? "" : "s"} match a tool call
          {unknownRefs.length > 0 && <span className="text-warn"> · {unknownRefs.join(", ")} match none</span>}
        </p>
      )}
    </div>
  );
}

/** Bold and code inside a cited paragraph, without a full Markdown pass. */
function InlineMd({ text }: { text: string }) {
  const parts = text.split(/(\*\*[^*]+\*\*|`[^`]+`)/g);
  return (
    <>
      {parts.map((p, i) =>
        p.startsWith("**") ? (
          <strong key={i} className="font-semibold">
            {p.slice(2, -2)}
          </strong>
        ) : p.startsWith("`") ? (
          <code key={i} className="rounded-xs bg-ink/[0.06] px-1 text-[0.86em]">
            {p.slice(1, -1)}
          </code>
        ) : (
          <span key={i}>{p}</span>
        ),
      )}
    </>
  );
}
