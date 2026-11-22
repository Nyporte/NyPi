// Where the user speaks from (decision D102): the hub or a connected device, and a folder. The
// conversation records it as `folder on device`, or just the folder.
import type { ChatTurn } from "@/api/types";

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
