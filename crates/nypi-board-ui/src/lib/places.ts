// Places stay typed from the board to the picker and back. Labels are for display only.
import type { Action, ChatTurn, Focus, UserAttachment } from "@/api/types";

export interface Spot extends Focus {
  label: string;
}

/** The full folder and the optional device, as a label for a recorded place. */
export function focusLabel(focus: Focus): string {
  return focus.device ? `${focus.device}:${focus.folder}` : focus.folder;
}

export function spotOf(focus: Focus): Spot {
  return { ...focus, label: focusLabel(focus) };
}

/** A place's identity is independent of how the page labels it. */
export function placeKey(focus: Focus): string {
  return JSON.stringify([focus.device, focus.folder]);
}

/** The places of the user's last messages, newest first, each once. */
export function recentSpots(turns: readonly Pick<ChatTurn, "focus">[], max = 4): Spot[] {
  const out: Spot[] = [];
  for (let i = turns.length - 1; i >= 0 && out.length < max; i--) {
    const focus = turns[i].focus;
    if (focus && !out.some((s) => placeKey(s) === placeKey(focus))) out.push(spotOf(focus));
  }
  return out;
}

export function placeLabel(device: string | null, folder: string): string | null {
  const f = folder.trim();
  if (!device) return f || null;
  return !f || f === "~" ? device : focusLabel({ device, folder: f });
}

/** A goal's project folder on disk (decision D144), as the place picker offers it. */
export interface Project {
  goal: string;
  spot: Spot;
}

/** The project folders of the open goals, each folder once, in the goals' order. */
export function goalProjects(goals: readonly { text: string; done: boolean; spot?: Focus }[], max = 4): Project[] {
  const out: Project[] = [];
  for (const goal of goals) {
    const focus = goal.spot;
    if (goal.done || !focus || out.some((p) => placeKey(p.spot) === placeKey(focus))) continue;
    out.push({ goal: goal.text, spot: spotOf(focus) });
    if (out.length >= max) break;
  }
  return out;
}

/** The `say` action of a message sent from `device` and `folder` (decision D102): the place only
 * when one is set, the folder trimmed, and the files only when there are some. A choice picked
 * beneath a reply goes out the same way (decision D144). */
export function sayAction(text: string, attachments: readonly UserAttachment[], device: string | null, folder: string, replyTo?: string): Extract<Action, { action: "say" }> {
  const f = folder.trim();
  return { action: "say", text, ...(replyTo ? { replyTo } : {}), ...(attachments.length ? { attachments: [...attachments] } : {}), ...(device ? { device } : {}), ...(f ? { folder: f } : {}) };
}
