// The composer's `@` menu (decision D144): what the user is typing after an `@` at the caret, what
// it may name (goals, project folders, tasks, notes of the vault), in what order, and the words put
// in its place. Pure, so the view only draws it.
//
// An `@` opens the menu only where a word begins (the start of the box, or after a space or a line
// break), so an address such as `user@example.com` never does.
import { focusLabel, placeKey } from "./places";
import type { Focus, TaskStanding } from "@/api/types";
import { STATUS } from "./words";

/** The `@word` the caret is in: where its `@` is, where it ends (the caret, or the rest of the word
 * after it), and the words typed after the `@`. */
export interface MentionToken {
  start: number;
  end: number;
  query: string;
}

/** The longest query still taken for a mention: past it, the user is writing, not naming. */
const MAX_QUERY = 64;

/** The `@word` at `caret` in `text`, if the caret is in one that begins a word. */
export function mentionAt(text: string, caret: number): MentionToken | null {
  if (caret < 0 || caret > text.length) return null;
  let at = caret - 1;
  while (at >= 0 && !/\s/.test(text[at]) && text[at] !== "@") at--;
  if (at < 0 || text[at] !== "@") return null;
  if (at > 0 && !/\s/.test(text[at - 1])) return null;
  const query = text.slice(at + 1, caret);
  if (query.length > MAX_QUERY) return null;
  let end = caret;
  while (end < text.length && !/\s/.test(text[end])) end++;
  return { start: at, end, query };
}

/** The words with the token replaced by `insert` and a space after it, and where the caret goes:
 * right after that space, ready for what the user writes next. */
export function replaceMention(text: string, token: MentionToken, insert: string): { text: string; caret: number } {
  const after = text.slice(token.end);
  const glue = after.startsWith(" ") || after.startsWith("\n") ? "" : " ";
  const before = text.slice(0, token.start) + insert + glue;
  return { text: before + after, caret: before.length + (glue ? 0 : 1) };
}

export type MentionKind = "goal" | "folder" | "task" | "note";

/** One thing the menu offers. */
export interface MentionItem {
  kind: MentionKind;
  /** Unique within the menu. */
  key: string;
  /** What the row shows. */
  label: string;
  /** A quieter second line: a task's state and place, a goal's project. */
  detail?: string;
  /** Words matched beside the label (an id, a path). */
  terms?: readonly string[];
  /** What is put in the box in place of the `@word`. */
  insert: string;
  /** Its structured place, taken as the composer's place when none is set. */
  spot?: Focus;
}

/** What the menu is drawn from, each list in its own order of recency or relevance. */
export interface MentionSources {
  goals?: readonly { id: string; text: string; done: boolean; project: string | null; plan: string | null; spot?: Focus }[];
  spots?: readonly Focus[];
  tasks?: readonly { id: string; goal: string; state: TaskStanding; place: Focus }[];
  notes?: readonly { path: string }[];
}

/** The open goals first, then the project folders, the tasks, and the notes, each once. */
export function mentionItems(sources: MentionSources): MentionItem[] {
  const items: MentionItem[] = [];
  const seen = new Set<string>();
  const push = (item: MentionItem) => {
    if (seen.has(item.key)) return;
    seen.add(item.key);
    items.push(item);
  };
  const goals = [...(sources.goals ?? [])].sort((a, b) => Number(a.done) - Number(b.done));
  for (const g of goals) {
    push({
      kind: "goal",
      key: `goal:${g.id}`,
      label: g.text,
      detail: [g.done ? "已完成" : null, g.spot ? focusLabel(g.spot) : g.project].filter(Boolean).join(" · ") || undefined,
      terms: [g.id, ...(g.project ? [g.project] : []), ...(g.spot ? [focusLabel(g.spot)] : [])],
      insert: `「${oneLine(g.text)}」(${g.id})`,
      ...(g.spot ? { spot: g.spot } : {}),
    });
  }
  // Keep the selection independent of its possibly ambiguous display label.
  const folderItem = (spot: Focus, detail?: string) => push({
    kind: "folder", key: `folder:${placeKey(spot)}`, label: focusLabel(spot), detail, insert: spot.folder, spot,
  });
  for (const spot of sources.spots ?? []) folderItem(spot);
  for (const goal of goals) if (goal.spot) folderItem(goal.spot, oneLine(goal.text));
  for (const t of sources.tasks ?? []) {
    push({ kind: "task", key: `task:${t.id}`, label: t.goal || t.id, detail: [t.id, STATUS[t.state], focusLabel(t.place)].filter(Boolean).join(" · "), terms: [t.id], insert: t.id });
  }
  for (const n of sources.notes ?? []) {
    push({ kind: "note", key: `note:${n.path}`, label: n.path, insert: n.path });
  }
  return items;
}

function oneLine(text: string): string {
  const line = text.replace(/\s+/g, " ").trim();
  return line.length > 60 ? `${line.slice(0, 59)}…` : line;
}

/** How well `query` matches `text`, lower is better: 0 the whole text or an id begins with it, 1 a
 * word of it does, 2 it is inside, 3 its letters are in order (two or more); null when it does not match. */
export function matchScore(text: string, query: string): number | null {
  const t = text.toLowerCase();
  const q = query.toLowerCase();
  if (!q) return 0;
  if (t.startsWith(q)) return 0;
  // Every place it is inside, so `site` in `~/projects/site` counts as a word though `s` is inside
  // `projects` first.
  let inside = false;
  for (let at = t.indexOf(q, 1); at > 0; at = t.indexOf(q, at + 1)) {
    if (/[\s/._\-「(]/.test(t[at - 1])) return 1;
    inside = true;
  }
  if (inside) return 2;
  // Letters in order only from two on: one letter is in almost everything.
  if (q.length < 2) return null;
  let i = 0;
  for (const ch of t) if (ch === q[i] && ++i === q.length) return 3;
  return null;
}

const KIND_ORDER: Record<MentionKind, number> = { goal: 0, folder: 1, task: 2, note: 3 };

/** The items `query` matches, best first (by how well, then goals, folders, tasks, notes, then in
 * their own order), at most `limit`. An empty query shows a few of each kind. */
export function rankMentions(items: readonly MentionItem[], query: string, limit = 8): MentionItem[] {
  const q = query.trim();
  if (!q) {
    const per: Record<MentionKind, number> = { goal: 3, folder: 2, task: 3, note: 2 };
    const out: MentionItem[] = [];
    for (const item of items) {
      if (per[item.kind] > 0) {
        per[item.kind]--;
        out.push(item);
      }
    }
    return out.sort((a, b) => KIND_ORDER[a.kind] - KIND_ORDER[b.kind]).slice(0, limit);
  }
  const scored: { item: MentionItem; score: number; index: number }[] = [];
  items.forEach((item, index) => {
    const scores = [item.label, ...(item.terms ?? [])].map((t) => matchScore(t, q)).filter((s): s is number => s !== null);
    if (scores.length) scored.push({ item, score: Math.min(...scores), index });
  });
  scored.sort((a, b) => a.score - b.score || KIND_ORDER[a.item.kind] - KIND_ORDER[b.item.kind] || a.index - b.index);
  return scored.slice(0, limit).map((s) => s.item);
}

/** The place a picked mention brings: its `spot`, only while the user has set neither a device nor a
 * folder. A device chosen by hand (`vps`, no folder yet) is the user's, and a mention of a folder on
 * the hub never takes it away; null when the place stays as it is. */
export function mentionPlace(spot: Focus | undefined, device: string | null, folder: string): Focus | null {
  if (!spot || device || folder.trim()) return null;
  return spot;
}
