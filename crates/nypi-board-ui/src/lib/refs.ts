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
 * Of the tasks a turn may be citing, the one it most likely means: the first whose 核验记录 verified
 * `ref` (a fast-lane task writes no `report.md`, so only its verified refs say it cited the step),
 * else the first whose report cites it, else the first that has the step at all, else the first.
 */
export function pickCitedTask<T extends { steps: StoryStep[]; report?: string | null; verifiedRefs?: readonly string[] }>(tasks: readonly T[], ref: string): T | null {
  return (
    tasks.find((t) => t.verifiedRefs?.includes(ref)) ??
    tasks.find((t) => (t.report ?? "").includes(`[${ref}]`)) ??
    tasks.find((t) => citedStep(t.steps, ref) !== null) ??
    tasks[0] ??
    null
  );
}

/** Whether a task surely is the one `ref` cites: its evidence verified it. Only that outranks every
 * other task in `pickCitedTask`; a report that names `ref` (or a step at that place) may yet be
 * passed over for a later task whose evidence verified it, so the search goes on past it. */
export function citesSurely(task: { verifiedRefs?: readonly string[] }, ref: string): boolean {
  return !!task.verifiedRefs?.includes(ref);
}

/** The most tasks a reply's citations are looked for in (the pool's own limit), and how many are read
 * at a time: a reply about one task reads one, and a reply about many never sends them all at once. */
export const CITE_TASKS_MAX = 32;
export const CITE_TASKS_BATCH = 6;

/** The tasks a turn tells of by itself, without a read: its stimulus's `taskIds` (decision D114),
 * each once, in order. */
export function stimulusTaskIds(turn: { stimulus: { taskIds: readonly string[] } | null }): string[] {
  return [...new Set(turn.stimulus?.taskIds ?? [])];
}

/** Reads the tasks of `ids` (at most `CITE_TASKS_MAX`) into `loaded`, `CITE_TASKS_BATCH` at a time,
 * until one surely cites `ref` (`citesSurely`) or none are left; a task that does not read is kept as `null`, so it
 * is not read again. Already loaded ids are skipped, so asking again for another `ref` only reads on. */
export async function loadCitedTasks<T extends { verifiedRefs?: readonly string[] }>(
  ids: readonly string[],
  ref: string,
  read: (id: string) => Promise<T | null>,
  loaded: Map<string, T | null>,
  aborted: () => boolean = () => false,
): Promise<void> {
  const wanted = ids.slice(0, CITE_TASKS_MAX);
  const found = () => wanted.some((id) => {
    const task = loaded.get(id);
    return !!task && citesSurely(task, ref);
  });
  while (!found() && !aborted()) {
    const next = wanted.filter((id) => !loaded.has(id)).slice(0, CITE_TASKS_BATCH);
    if (!next.length) return;
    const tasks = await Promise.all(next.map((id) => read(id).catch(() => null)));
    if (aborted()) return;
    next.forEach((id, i) => loaded.set(id, tasks[i]));
  }
}
