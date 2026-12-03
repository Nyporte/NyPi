// Safe Markdown (no raw HTML): code blocks with their language and Copy, links inside the board
// routed in place, `[[wikilinks]]` leading into Brain › Vault, and, where the reader gives `onCite`,
// a worker's `[tN]` citations as marks that open the cited tool call.
import clsx from "clsx";
import { createContext, memo, useContext, useRef, type ReactNode } from "react";
import ReactMarkdown, { defaultUrlTransform, type Components } from "react-markdown";
import { Link } from "react-router-dom";
import remarkGfm from "remark-gfm";
import { withoutFrontMatter } from "@/lib/format";
import { blocksOf } from "@/lib/pace";
import { citeOf, linkReferences } from "@/lib/refs";
import { linkKind } from "@/lib/routes";
import { CopyButton } from "./ui";

function textOf(node: ReactNode): string {
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(textOf).join("");
  if (node && typeof node === "object" && "props" in node) return textOf((node as { props: { children?: ReactNode } }).props.children);
  return "";
}

const CiteContext = createContext<((ref: string) => void) | null>(null);

function Cite({ id }: { id: string }) {
  const onCite = useContext(CiteContext);
  return (
    <button
      type="button"
      onClick={() => onCite?.(id)}
      title={`Show the tool call ${id} cites`}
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

function transform(url: string): string {
  return defaultUrlTransform(url);
}

export const Markdown = memo(function Markdown({ text, className, variant = "reply", onCite }: {
  text: string;
  className?: string;
  variant?: "reply" | "note" | "ui";
  /** Makes `[tN]` citations marks that call this with `tN`. */
  onCite?: (ref: string) => void;
}) {
  const source = linkReferences(withoutFrontMatter(text), !!onCite);
  return (
    <div className={clsx("prose-lucia", variant === "note" && "prose-note", variant === "ui" && "prose-ui", className)}>
      <CiteContext.Provider value={onCite ?? null}>
        <ReactMarkdown remarkPlugins={[remarkGfm]} components={components} urlTransform={transform} skipHtml>
          {source}
        </ReactMarkdown>
      </CiteContext.Provider>
    </div>
  );
});

type HastNode = { type: string; tagName?: string; value?: string; children?: HastNode[]; position?: { start: { offset?: number } }; properties?: Record<string, unknown> };

const segmenter = typeof Intl !== "undefined" && "Segmenter" in Intl ? new Intl.Segmenter(undefined, { granularity: "word" }) : null;

/** Each word from `from` on (an offset in the Markdown source) in a `span.word`, which fades in once
 * as it is added (index.css); code is left whole. Words before `from` were on screen already. */
function rehypeWords({ from }: { from: number }) {
  const split = (node: HastNode): HastNode[] => {
    const text = node.value ?? "";
    const base = node.position?.start.offset ?? Number.MAX_SAFE_INTEGER;
    const parts = segmenter ? [...segmenter.segment(text)].map((p) => ({ at: p.index, text: p.segment })) : text.split(/(\s+)/).reduce<{ at: number; text: string }[]>((all, t) => [...all, { at: all.length ? all[all.length - 1].at + all[all.length - 1].text.length : 0, text: t }], []);
    return parts
      .filter((part) => part.text)
      .map((part) =>
        /^\s+$/.test(part.text) || base + part.at < from
          ? { type: "text", value: part.text }
          : { type: "element", tagName: "span", properties: { className: ["word"] }, children: [{ type: "text", value: part.text }] },
      );
  };
  const walk = (node: HastNode) => {
    if (!node.children || node.tagName === "code" || node.tagName === "pre") return;
    node.children = node.children.flatMap((child) => (child.type === "text" ? split(child) : (walk(child), [child])));
  };
  return (tree: HastNode) => walk(tree);
}

/** One block of a reply being written. While its words may still be fading in, each word from
 * `from` on (an offset in this block) fades in as it is added; after, it is plain Markdown, parsed
 * once. Keyed by where it starts in the reply, it keeps its words on screen as the reply grows. */
const StreamBlock = memo(function StreamBlock({ source, fading, from }: { source: string; fading: boolean; from: number }) {
  return (
    <ReactMarkdown remarkPlugins={[remarkGfm]} rehypePlugins={fading ? [[rehypeWords, { from }]] : []} components={components} urlTransform={transform} skipHtml>
      {source}
    </ReactMarkdown>
  );
});

/** How long a word takes to fade in (index.css `.word`), and a little more. */
const FADE_MS = 700;

/** A reply as it is being written, all in one `prose-lucia` so it reads as the finished reply will,
 * each new word fading in. `from`: where the words begin that were on screen before (a page opened
 * mid-reply, a record taking over from its stream), which do not fade in again. */
export function StreamingMarkdown({ text, from = 0, className }: { text: string; from?: number; className?: string }) {
  const history = useRef<{ at: number; length: number }[]>([]);
  const now = Date.now();
  const marks = history.current;
  if (!marks.length || marks[marks.length - 1].length !== text.length) marks.push({ at: now, length: text.length });
  while (marks.length > 1 && marks[1].at <= now - FADE_MS) marks.shift();
  // The text as it stood a fade ago: a block that ended by then has faded in whole.
  const steady = marks[0].at <= now - FADE_MS ? marks[0].length : from;
  return (
    <div className={clsx("prose-lucia", className)}>
      {blocksOf(text).map((block) => (
        <StreamBlock key={block.at} source={block.text} fading={block.at + block.text.length > steady} from={from - block.at} />
      ))}
    </div>
  );
}
