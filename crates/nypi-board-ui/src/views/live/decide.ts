// How a choice beneath one of Lucia's replies reaches the conversation (decision D144): picked, its
// words go out at once as the user's message, through the composer's own way of sending (its
// waiting bubble, its place, its guard against a second send); edited, they wait in the composer.
// The Live view provides it; the cards, deep in the memoized list of turns, read it.
import { createContext, useContext } from "react";

export interface Decide {
  /** Sends `reply` as the user's message; `key` names the choice while it is on its way. */
  pick(key: string, reply: string, turnId: string): void;
  /** Puts `reply` in the composer, the caret after it, to be changed before it is sent. */
  edit(reply: string, turnId: string): void;
  /** The choice on its way, if one is: every other waits until it is sent. */
  sending: string | null;
}

const DecideContext = createContext<Decide>({ pick: () => {}, edit: () => {}, sending: null });

export const DecideProvider = DecideContext.Provider;

export function useDecide(): Decide {
  return useContext(DecideContext);
}

/** The key of a turn's choice while it is on its way. */
export function choiceKey(turnId: string, index: number): string {
  return `${turnId}#${index}`;
}

/** Sends one choice at a time (decision D144): a pick while another is on its way is refused, so a
 * double click sends once; `onSending` hears which choice is on its way, and null when it settled,
 * sent or not. */
export function choiceSender(say: (reply: string, turnId: string) => Promise<boolean>, onSending: (key: string | null) => void): (key: string, reply: string, turnId: string) => boolean {
  let inFlight = false;
  return (key, reply, turnId) => {
    if (inFlight) return false;
    inFlight = true;
    onSending(key);
    void say(reply, turnId)
      .catch(() => false)
      .finally(() => {
        inFlight = false;
        onSending(null);
      });
    return true;
  };
}
