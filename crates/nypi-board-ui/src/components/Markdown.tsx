// Safe Markdown (no raw HTML): code blocks with their language and Copy, links inside the board
// routed in place, `[[wikilinks]]` leading into Brain › Vault, and, where the reader gives `onCite`,
// a worker's `[tN]` citations as marks that open the cited tool call, or, where it gives `cite`,
// marks it draws itself (a task's 执行报告 beside its 核验记录).
import clsx from "clsx";
import { createContext, memo, useContext, useMemo, useRef, type ComponentType, type ReactNode } from "react";
import ReactMarkdown, { defaultUrlTransform, type Components } from "react-markdown";
import { Link } from "react-router-dom";
import remarkGfm from "remark-gfm";
import { withoutFrontMatter } from "@/lib/format";
import { BlockScanner } from "@/lib/blocks";
import { citeOf, linkReferences } from "@/lib/refs";
import { linkKind } from "@/lib/routes";
import { CopyButton } from "./ui";

function textOf(node: ReactNode): string {
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(textOf).join("");
  if (node && typeof node === "object" && "props" in node) return textOf((node as { props: { children?: ReactNode } }).props.children);
  return "";
}

/** How a citation is drawn: by the reader's own mark, else as a button that calls `onCite`. */
interface CiteWay {
  onCite: ((ref: string) => void) | null;
  As: ComponentType<{ id: string }> | null;
}

const CiteContext = createContext<CiteWay>({ onCite: null, As: null });

function Cite({ id }: { id: string }) {
  const { onCite, As } = useContext(CiteContext);
  if (As) return <As id={id} />;
  return (
    <button
      type="button"
      onClick={() => onCite?.(id)}
      title={`查看 ${id} 引用的工具调用`}
      className="cite mx-[1px] inline-flex items-center rounded-sm bg-ink/[0.06] px-[5px] align-[0.08em] font-mono text-[0.72em] font-medium leading-[1.55] text-ink-2 no-underline transition-colors hover:bg-accent hover:on-fill focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent/40"
    >
      {id}
    </button>
  );
}

const components: Components = {
  a({ href, id, children }) {
    const cite = citeOf(href);
    if (cite) return <Cite id={cite} />;
    switch (linkKind(href)) {
      case "none":
        return <span>{children}</span>;
      case "board":
        return <Link to={href!}>{children}</Link>;
      case "fragment":
        // Within the page: a footnote and its way back, which is found by the mark's own id.
        return (
          <a href={href} id={id}>
            {children}
          </a>
        );
      case "outside":
        return (
          <a href={href} target="_blank" rel="noreferrer noopener">
            {children}
          </a>
        );
    }
  },
  pre({ children }) {
    const child = Array.isArray(children) ? children[0] : children;
    const className = (child as { props?: { className?: string } })?.props?.className ?? "";
    const lang = /language-([\w+-]+)/.exec(className)?.[1] ?? "";
    const text = textOf(children).replace(/\n$/, "");
    return (
      <div className="not-prose group my-3 overflow-hidden rounded-md border bg-code">
        <div className="flex h-8 items-center justify-between border-b px-3">
          <span className="font-sans text-2xs font-medium text-ink-3">{lang || "text"}</span>
          <CopyButton text={text} />
        </div>
        <pre className="overflow-x-auto px-3.5 py-3 font-mono text-xs leading-[1.65] text-ink">
          <code>{text}</code>
        </pre>
      </div>
    );
  },
  table({ children }) {
    return (
      <div className="not-prose my-3 overflow-x-auto rounded-md border">
        <table className="w-full border-collapse font-sans text-sm [&_td]:border-t [&_td]:px-3 [&_td]:py-2 [&_th]:bg-sunken/60 [&_th]:px-3 [&_th]:py-2 [&_th]:text-left [&_th]:font-medium [&_th]:text-ink-2">
          {children}
        </table>
      </div>
    );
  },
};

/** The plugins every Markdown here is parsed with: one array for the page's life, so a re-render
 * never hands react-markdown a new one. */
const PLUGINS = [remarkGfm];

function transform(url: string): string {
  return defaultUrlTransform(url);
}

export const Markdown = memo(function Markdown({ text, className, variant = "reply", onCite, cite }: {
  text: string;
  className?: string;
  variant?: "reply" | "note" | "ui";
  /** Makes `[tN]` citations marks that call this with `tN`. */
  onCite?: (ref: string) => void;
  /** Draws each `[tN]` citation (outside code) with this. Keep it one component for the page's
   * life: a new one would draw the whole text again. It wins over `onCite`. */
  cite?: ComponentType<{ id: string }>;
}) {
  const source = linkReferences(withoutFrontMatter(text), !!(onCite || cite));
  const way = useMemo<CiteWay>(() => ({ onCite: onCite ?? null, As: cite ?? null }), [onCite, cite]);
  return (
    <div className={clsx("prose-lucia", variant === "note" && "prose-note", variant === "ui" && "prose-ui", className)}>
      <CiteContext.Provider value={way}>
        <ReactMarkdown remarkPlugins={PLUGINS} components={components} urlTransform={transform} skipHtml>
          {source}
        </ReactMarkdown>
      </CiteContext.Provider>
    </div>
  );
});

/** One block of a reply being written, parsed alone. Keyed by where it starts in the reply, a
 * finished block is not parsed again as the reply grows: only the last one changes. */
const StreamBlock = memo(function StreamBlock({ source }: { source: string }) {
  return (
    <ReactMarkdown remarkPlugins={PLUGINS} components={components} urlTransform={transform} skipHtml>
      {source}
    </ReactMarkdown>
  );
});

/** A reply as it is being written, all in one `prose-lucia` so it reads as the finished reply will.
 * Drawn as its pieces arrive (the live stream gathers them once a frame, api/live.ts); its scanner
 * reads only what each frame added, not the reply again from its start. */
export function StreamingMarkdown({ text, className }: { text: string; className?: string }) {
  const scanner = useRef<BlockScanner | null>(null);
  scanner.current ??= new BlockScanner();
  const blocks = scanner.current.blocks(text);
  return (
    <div className={clsx("prose-lucia", className)}>
      {blocks.map((block) => (
        <StreamBlock key={block.at} source={block.text} />
      ))}
    </div>
  );
}
