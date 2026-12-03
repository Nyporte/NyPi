// `[[wikilinks]]` in Lucia's notes and replies: turned into ordinary Markdown links to Brain › Vault
// before rendering, and resolved against the vault's notes by path or by name.

/** A label may hold a worker's `[tN]`, the one bracketed thing a wikilink keeps. */
const WIKILINK = /\[\[([^\]\n|]+)(?:\|((?:\[t\d+\]|[^\]\n])+))?\]\]/g;

/** The href a wikilink to `target` gets. */
export function wikiHref(target: string): string {
  return `/brain?tab=vault&link=${encodeURIComponent(target.trim())}`;
}

/** Markdown with every `[[target]]` or `[[target|label]]` outside code made a link. */
export function linkWikilinks(markdown: string): string {
  // Fenced blocks and inline code keep their text as written.
  const parts = markdown.split(/(```[\s\S]*?```|`[^`\n]*`)/g);
  return parts
    .map((part, i) =>
      i % 2 === 1
        ? part
        : part.replace(WIKILINK, (_, target: string, label?: string) => {
            // A `[tN]` is escaped: it reads as written, and `linkCitations` leaves it alone.
            const text = (label ?? target).trim().replace(/\[(t\d+)\]|[[\]]/g, (_, ref?: string) => (ref ? `\\[${ref}\\]` : ""));
            return `[${text}](${wikiHref(target)})`;
          }),
    )
    .join("");
}

/** The note a wikilink means: an exact path, a path without `.md`, or a note by its file name. */
export function resolveWikilink(target: string, paths: string[]): string | null {
  const t = target.trim().replace(/^\/+/, "");
  if (!t) return null;
  const lower = t.toLowerCase();
  const withMd = lower.endsWith(".md") ? lower : `${lower}.md`;
  const exact = paths.find((p) => p.toLowerCase() === lower || p.toLowerCase() === withMd);
  if (exact) return exact;
  const tail = paths.find((p) => p.toLowerCase().endsWith(`/${withMd}`));
  if (tail) return tail;
  const base = (p: string) => p.toLowerCase().split("/").pop()!.replace(/\.md$/, "");
  const name = withMd.replace(/\.md$/, "").split("/").pop()!;
  return paths.find((p) => base(p) === name) ?? null;
}
