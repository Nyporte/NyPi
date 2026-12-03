// The `[tN]` references a worker's report cites, matched to the tool steps of its story: a step is
// cited by the `[tN]` its output was marked with, else by its place among the task's tool steps.
import type { StoryStep } from "@/api/types";
import { linkWikilinks } from "./wikilinks";

export function stepRefs(steps: StoryStep[]): (string | null)[] {
  let count = 0;
  return steps.map((step) => {
    if (step.kind !== "tool") return null;
    count += 1;
    const m = /^\[t(\d+)\]/.exec(step.output ?? "");
    return m ? `t${m[1]}` : `t${count}`;
  });
}

/** Every distinct `tN` a text cites, in order of first citation. */
export function citedRefs(text: string): string[] {
  const seen = new Set<string>();
  for (const m of text.matchAll(/\[(t\d+)\]/g)) seen.add(m[1]);
  return [...seen];
}

/** The text split into plain runs and `[tN]` citations, for highlighting. */
export function splitRefs(text: string): { text: string; ref: string | null }[] {
  const out: { text: string; ref: string | null }[] = [];
  let last = 0;
  for (const m of text.matchAll(/\[(t\d+)\]/g)) {
    if (m.index! > last) out.push({ text: text.slice(last, m.index), ref: null });
    out.push({ text: m[0], ref: m[1] });
    last = m.index! + m[0].length;
  }
  if (last < text.length) out.push({ text: text.slice(last), ref: null });
  return out;
}

/** The href a citation link gets before rendering; `citeOf` reads it back. */
export const CITE_PREFIX = "#cite-";

export function citeOf(href: string | undefined): string | null {
  return href && href.startsWith(CITE_PREFIX) && /^t\d+$/.test(href.slice(CITE_PREFIX.length)) ? href.slice(CITE_PREFIX.length) : null;
}

/**
 * Markdown with every `[tN]` outside code made a citation link. Chat often wraps a run of
 * citations in backticks (`` `[t1][t2]` ``); inline code holding nothing but citations is
 * unwrapped so they link too, while any other code keeps its text as written.
 */
export function linkCitations(markdown: string): string {
  const link = (text: string) => text.replace(/(?<!\[)\[(t\d+)\](?![(\]])/g, (_, ref: string) => `[${ref}](${CITE_PREFIX}${ref})`);
  const parts = markdown.split(/(```[\s\S]*?```|`[^`\n]*`)/g);
  return parts
    .map((part, i) => {
      if (i % 2 === 0) return link(part);
      if (/^`\s*(\[t\d+\]\s*)+`$/.test(part)) return link(part.slice(1, -1).trim());
      return part;
    })
    .join("");
}

/** Markdown as it is rendered: its wikilinks made links, then, when `cites`, its citations. In that
 * order, since a `[tN]` inside `[[path|label]]` is the label's, and a link put there first would
 * leave no wikilink to find. */
export function linkReferences(markdown: string, cites: boolean): string {
  const linked = linkWikilinks(markdown);
  return cites ? linkCitations(linked) : linked;
}

/** The tool step a citation names, by `stepRefs`' rule. */
export function citedStep(steps: StoryStep[], ref: string): Extract<StoryStep, { kind: "tool" }> | null {
  const i = stepRefs(steps).indexOf(ref);
  const step = i >= 0 ? steps[i] : null;
  return step && step.kind === "tool" ? step : null;
}

/** Task ids (`t-…`) named in a text, in order. */
export function taskIdsIn(text: string): string[] {
  return [...new Set(text.match(/\bt-[0-9a-f]{6,}\b/g) ?? [])];
}

/**
 * Of the tasks a turn may be citing, the one it most likely means: the first whose report cites
 * `ref`, else the first that has the step at all, else the first.
 */
export function pickCitedTask<T extends { steps: StoryStep[]; report?: string | null }>(tasks: T[], ref: string): T | null {
  return (
    tasks.find((t) => (t.report ?? "").includes(`[${ref}]`)) ??
    tasks.find((t) => citedStep(t.steps, ref) !== null) ??
    tasks[0] ??
    null
  );
}
