// Where the user speaks from (decision D102): the hub or a connected device, and a folder. The
// conversation records it as `folder on device`, or just the folder; a goal's project folder
// (`GoalCard.spot`, decision D144) reads the same way.
import type { Action, ChatTurn, UserAttachment } from "@/api/types";

export interface Spot {
  device: string | null;
  folder: string;
  label: string;
}

export function spotOf(focus: string): Spot {
  const i = focus.lastIndexOf(" on ");
  if (i > 0) {
    const device = focus.slice(i + 4);
    if (!device.includes("/")) return { device, folder: focus.slice(0, i), label: focus };
  }
  return { device: null, folder: focus, label: focus };
}

/** The places of the user's last messages, newest first, each once. */
export function recentSpots(turns: ChatTurn[], max = 4): Spot[] {
  const out: Spot[] = [];
  for (let i = turns.length - 1; i >= 0 && out.length < max; i--) {
    const focus = turns[i].focus?.trim();
    if (focus && !out.some((s) => s.label === focus)) out.push(spotOf(focus));
  }
  return out;
}

export function placeLabel(device: string | null, folder: string): string | null {
  const f = folder.trim();
  if (!device) return f || null;
  return !f || f === "~" ? device : `${f} on ${device}`;
}

/** A goal's project folder on disk (decision D144), as the place picker offers it. */
export interface Project {
  goal: string;
  spot: Spot;
}

/** The project folders of the open goals, each folder once, in the goals' order. */
export function goalProjects(goals: readonly { text: string; done: boolean; spot?: string }[], max = 4): Project[] {
  const out: Project[] = [];
  for (const goal of goals) {
    const focus = goal.spot?.trim();
    if (goal.done || !focus || out.some((p) => p.spot.label === focus)) continue;
    out.push({ goal: goal.text, spot: spotOf(focus) });
    if (out.length >= max) break;
  }
  return out;
}

/** The `say` action of a message sent from `device` and `folder` (decision D102): the place only
 * when one is set, the folder trimmed, and the files only when there are some. A choice picked
 * beneath a reply goes out the same way (decision D144). */
export function sayAction(text: string, attachments: readonly UserAttachment[], device: string | null, folder: string): Extract<Action, { action: "say" }> {
  const f = folder.trim();
  return { action: "say", text, ...(attachments.length ? { attachments: [...attachments] } : {}), ...(device ? { device } : {}), ...(f ? { folder: f } : {}) };
}
