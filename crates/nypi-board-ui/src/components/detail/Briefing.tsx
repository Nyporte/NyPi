// An activation's Briefing Pack: what was looked up for it before its first model call.
import { useState } from "react";
import { Link } from "react-router-dom";
import type { BriefingItemView, BriefingKind } from "@/api/types";
import { wikiHref } from "@/lib/wikilinks";
import { BRIEFING_KIND } from "@/lib/words";
import { Reveal } from "./parts";

/** The kinds that stand out; the rest are a plain tag. */
const KIND_TONE: Partial<Record<BriefingKind, string>> = {
  plan: "tag-accent",
  memory: "tag-spark",
  asset: "tag-warn",
  findings: "tag-ok",
};

function Item({ item }: { item: BriefingItemView }) {
  const [open, setOpen] = useState(false);
  return (
    <li className="rounded-md border bg-raised">
      <button type="button" className="flex w-full items-start gap-2.5 px-3 py-2.5 text-left" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        <span className={`tag mt-px shrink-0 ${KIND_TONE[item.kind] ?? ""}`}>{BRIEFING_KIND[item.kind]}</span>
        <span className="min-w-0 flex-1">
          <span className="block text-sm font-medium text-ink">{item.title}</span>
          {item.path && <span className="mt-0.5 block truncate font-mono text-2xs text-ink-3">{item.path}</span>}
        </span>
      </button>
      <Reveal open={open}>
        <div className="border-t px-3 pb-3 pt-2.5">
          <p className="whitespace-pre-wrap text-sm leading-relaxed text-ink-2">{item.text || "—"}</p>
          {item.links.length > 0 && (
            <div className="mt-2 flex flex-wrap gap-1.5">
              {item.links.map((l) => (
                <Link key={l} to={wikiHref(l)} className="tag hover:text-ink">
                  [[{l.split("/").pop()}]]
                </Link>
              ))}
            </div>
          )}
          {item.path && (
            <Link to={`/brain?tab=vault&path=${encodeURIComponent(item.path)}`} className="link mt-2 inline-block text-xs">
              在 Vault 中打开
            </Link>
          )}
        </div>
      </Reveal>
    </li>
  );
}

export function BriefingPack({ items, tookMs }: { items: BriefingItemView[]; tookMs?: number }) {
  if (!items.length) return <p className="text-sm text-ink-3">没有预先准备的内容</p>;
  return (
    <div>
      <ul className="space-y-1.5">
        {items.map((item, i) => (
          <Item key={i} item={item} />
        ))}
      </ul>
      {tookMs != null && <p className="num mt-2 text-2xs text-ink-3">用时 {tookMs} ms，仅依据关键词与 Vault 索引</p>}
    </div>
  );
}
