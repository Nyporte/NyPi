// When each plane's flight last heard from its own events, and when flights ended: what lets the
// store tell a `now` snapshot that is merely late from one that says something new. It belongs to
// the store (`useBoard`'s `flightTimes`), so a store set back to its start forgets it too.

/** How long a flight is trusted over a snapshot after its last word or its end. */
export const QUIET_MS = 4000;

/** Ended flights remembered at most; the oldest is forgotten first. */
const ENDED_KEPT = 50;

export class FlightTimes {
  private heardAt = new Map<string, number>();
  private endedAt = new Map<string, number>();

  /** A slot's flight spoke by its own events (a plane, a word, a tool call). */
  heard(slot: string, at = Date.now()) {
    this.heardAt.set(slot, at);
  }

  /** A flight ended. */
  ended(id: string, at = Date.now()) {
    this.endedAt.delete(id);
    this.endedAt.set(id, at);
    if (this.endedAt.size > ENDED_KEPT) this.endedAt.delete(this.endedAt.keys().next().value!);
  }

  /** A flight flies again by its id (a retried reply, a resumed activation). */
  resumed(id: string) {
    this.endedAt.delete(id);
  }

  /** The slot has heard nothing for a while: a snapshot may end its flight. */
  quiet(slot: string, at = Date.now()): boolean {
    return at - (this.heardAt.get(slot) ?? 0) > QUIET_MS;
  }

  /** The flight ended just now: a snapshot built before its end may not bring it back. */
  justEnded(id: string, at = Date.now()): boolean {
    const ended = this.endedAt.get(id);
    return ended !== undefined && at - ended < QUIET_MS;
  }
}
