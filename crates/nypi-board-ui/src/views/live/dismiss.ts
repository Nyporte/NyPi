// 忽略 on something that waits on the user (decision D146): the board is told (`acknowledge`, by the
// item's own key as the wire carries it), and the Live view lets go of the item at once, ahead of
// the board's next snapshot. The Live view provides what lets go; the buttons, deep in the memoized
// list of turns and at the conversation's tail, read it.
import { createContext, useCallback, useContext } from "react";
import { act } from "@/api/client";

const DismissedContext = createContext<(key: string) => void>(() => {});

export const DismissedProvider = DismissedContext.Provider;

/** Takes an item out of what waits, by its inbox key. True when the board took it; a refusal is
 * told by the action's own toast, and the item stays. */
export function useDismiss(): (key: string) => Promise<boolean> {
  const dismissed = useContext(DismissedContext);
  return useCallback(
    async (key: string) => {
      const result = await act({ action: "acknowledge", key }, { quiet: true });
      if (result.ok) dismissed(key);
      return result.ok;
    },
    [dismissed],
  );
}
