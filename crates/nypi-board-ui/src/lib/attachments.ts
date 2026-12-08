// What sits beneath a chat reply (decision D114): each attachment's chip (its words, its icon, its
// tone, where it opens), and how a reply and the lookup that follows it read as one exchange: the
// follow-up bubble sits under its parent, and the pair shows its trace card once, on the later turn.
import type { ChatTurn, TurnAttachment } from "@/api/types";
import { plural } from "./format";

export type ChipIcon = "report" | "evidence" | "evidenceWarn" | "note" | "file" | "link" | "lookups";

const TITLE_CHARS = 28;

/** The last part of a path, without a Markdown note's `.md`. */
export function basename(path: string): string {
  const last = path.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? path;
  return last.replace(/\.md$/i, "") || path;
}

function truncate(text: string, chars: number): string {
  const all = Array.from(text.trim());
  return all.length > chars ? `${all.slice(0, chars - 1).join("").trimEnd()}…` : all.join("");
}

/** A target that may open in a new tab: plain http(s) only, never a script or data address. */
export function safeUrl(target: string): string | null {
  return /^https?:\/\/[^\s]+$/i.test(target.trim()) ? target.trim() : null;
}

/** Whether the Evidence chip should warn: a change nothing checked, or a citation that matches nothing. */
export function evidenceWarns(a: Extract<TurnAttachment, { kind: "evidence" }>): boolean {
  return a.uncheckedChange || a.unknown > 0;
}

/** Whether a chip leads out of the board (a link in a new tab) rather than into the drawer. */
export function opensOutside(a: TurnAttachment): boolean {
  return a.kind === "artifact" && a.artifactKind === "url" && safeUrl(a.target) !== null;
}

export function chipIcon(a: TurnAttachment): ChipIcon {
  switch (a.kind) {
    case "report":
      return "report";
    case "evidence":
      return evidenceWarns(a) ? "evidenceWarn" : "evidence";
    case "vaultNote":
      return "note";
    case "artifact":
      return a.artifactKind === "url" ? "link" : a.artifactKind === "vault" ? "note" : "file";
    case "lookups":
      return "lookups";
  }
}

/** The chip's words. `reports` is how many report chips the turn has: with several, each names its task. */
export function chipLabel(a: TurnAttachment, reports = 1): string {
  switch (a.kind) {
    case "report":
      return reports > 1 && a.title.trim() ? truncate(a.title, TITLE_CHARS) : "报告";
    case "evidence":
      if (a.verified > 0) return `证据 · ${plural(a.verified, "次校验")}`;
      if (a.changes > 0) return `证据 · ${plural(a.changes, "处改动")}`;
      return "证据";
    case "vaultNote":
      return basename(a.path) || a.label || "笔记";
    case "artifact":
      return truncate(a.label.trim() || basename(a.target) || a.target, TITLE_CHARS + 8);
    case "lookups":
      return plural(a.count, "次查询");
  }
}

/** A quiet second part of a chip, when something went wrong: `1 次失败`, `2 次超时`. */
export function chipHint(a: TurnAttachment): string | null {
  if (a.kind === "lookups") {
    const parts: string[] = [];
    if (a.errors > 0) parts.push(`${a.errors} 次失败`);
    if (a.timedOut > 0) parts.push(`${a.timedOut} 次超时`);
    return parts.length ? parts.join("，") : null;
  }
  if (a.kind === "evidence") {
    if (a.uncheckedChange) return "未校验的改动";
    if (a.unknown > 0) return `${a.unknown} 条未匹配`;
  }
  return null;
}

/** What the chip says on hover. */
export function chipTitle(a: TurnAttachment): string {
  switch (a.kind) {
    case "report":
      return a.title ? `“${a.title}”的报告` : "任务报告";
    case "evidence": {
      const parts = [`${plural(a.verified, "条引用")}与工具调用相符`];
      if (a.unknown > 0) parts.push(`${a.unknown} 条无匹配`);
      if (a.changes > 0) parts.push(plural(a.changes, "处改动"));
      if (a.uncheckedChange) parts.push("有改动未经校验");
      return parts.join(" · ");
    }
    case "vaultNote":
      return a.label && a.label !== basename(a.path) ? `${a.label} · ${a.path}` : a.path;
    case "artifact":
      return a.target;
    case "lookups":
      return a.tools.length ? a.tools.join(", ") : "Lucia 查询的内容";
  }
}

/** A stable key for a chip in its row. */
export function attachmentKey(a: TurnAttachment, i: number): string {
  switch (a.kind) {
    case "report":
    case "evidence":
      return `${a.kind}:${a.taskId}`;
    case "vaultNote":
      return `note:${a.path}`;
    case "artifact":
      return `artifact:${a.artifactKind}:${a.target}:${i}`;
    case "lookups":
      return "lookups";
  }
}

type Linked = Pick<ChatTurn, "turnId" | "origin" | "parentTurnId">;

/** Whether the turn at `i` is a lookup that follows its own reply straight away (a follow-up bubble). */
export function isFollowUp(turns: Linked[], i: number): boolean {
  const turn = turns[i];
  return !!turn && turn.origin === "chatLookup" && i > 0 && !!turn.parentTurnId && turns[i - 1].turnId === turn.parentTurnId;
}

/**
 * The turns whose trace card is left out: a reply followed straight away by its own lookup in the
 * same trace shows the card once, on the lookup. `traceOf` names a turn's trace, if known.
 */
export function tracesShownOnce(turns: Linked[], traceOf: (turnId: string) => string | undefined): Set<string> {
  const hidden = new Set<string>();
  for (let i = 1; i < turns.length; i++) {
    if (!isFollowUp(turns, i)) continue;
    const parent = turns[i - 1];
    // Hidden from the start, not once the traces arrive: the card never moves from one to the other.
    const trace = traceOf(parent.turnId);
    const child = traceOf(turns[i].turnId);
    if (trace === undefined || child === undefined || trace === child) hidden.add(parent.turnId);
  }
  return hidden;
}
