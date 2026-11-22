// Safe Markdown (no raw HTML): code blocks with their language and Copy, links inside the board
// routed in place, `[[wikilinks]]` leading into Brain › Vault, and, where the reader gives `onCite`,
// a worker's `[tN]` citations as marks that open the cited tool call.
import clsx from "clsx";
import { createContext, memo, useContext, type ReactNode } from "react";
import ReactMarkdown, { defaultUrlTransform, type Components } from "react-markdown";
import { Link } from "react-router-dom";
import remarkGfm from "remark-gfm";
import { citeOf, linkCitations } from "@/lib/refs";
import { linkWikilinks } from "@/lib/wikilinks";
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
      className="cite mx-[1px] inline-flex items-center rounded-[5px] bg-ink/[0.06] px-[5px] align-[0.08em] font-mono text-[0.72em] font-medium leading-[1.55] text-ink-2 no-underline transition-colors hover:bg-accent hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent/40"
    >
      {id}
    </button>
  );
}

const components: Components = {
  a({ href, children }) {
    const cite = citeOf(href);
    if (cite) return <Cite id={cite} />;
    if (href && href.startsWith("/")) {
      return <Link to={href}>{children}</Link>;
    }
    return (
      <a href={href} target="_blank" rel="noreferrer noopener">
        {children}
      </a>
    );
  },
  pre({ children }) {
    const child = Array.isArray(children) ? children[0] : children;
    const className = (child as { props?: { className?: string } })?.props?.className ?? "";
    const lang = /language-([\w+-]+)/.exec(className)?.[1] ?? "";
    const text = textOf(children).replace(/\n$/, "");
    return (
      <div className="not-prose group my-3 overflow-hidden rounded-[12px] border bg-code">
        <div className="flex h-8 items-center justify-between border-b px-3">
          <span className="font-sans text-2xs font-medium text-ink-3">{lang || "text"}</span>
          <CopyButton text={text} />
        </div>
        <pre className="overflow-x-auto px-3.5 py-3 font-mono text-[12.5px] leading-[1.65] text-ink">
          <code>{text}</code>
        </pre>
      </div>
    );
  },
  table({ children }) {
    return (
      <div className="not-prose my-3 overflow-x-auto rounded-[12px] border">
        <table className="w-full border-collapse font-sans text-[13px] [&_td]:border-t [&_td]:px-3 [&_td]:py-2 [&_th]:bg-sunken/60 [&_th]:px-3 [&_th]:py-2 [&_th]:text-left [&_th]:font-medium [&_th]:text-ink-2">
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
  const source = onCite ? linkCitations(text) : text;
  return (
    <div className={clsx("prose-lucia", variant === "note" && "prose-note", variant === "ui" && "prose-ui", className)}>
      <CiteContext.Provider value={onCite ?? null}>
        <ReactMarkdown remarkPlugins={[remarkGfm]} components={components} urlTransform={transform} skipHtml>
          {linkWikilinks(source)}
        </ReactMarkdown>
      </CiteContext.Provider>
    </div>
  );
});
