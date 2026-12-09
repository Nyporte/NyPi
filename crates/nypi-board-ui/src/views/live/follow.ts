// How what the conversation writes keeps a reader at the bottom: each part that draws new output
// (a reply being written) says so as it is drawn, and the view follows if the reader is pinned
// there. Growth nobody announced (a trace or a disclosure the reader opened) is left where it is.
import { createContext, useContext, useLayoutEffect, type DependencyList } from "react";

const FollowContext = createContext<() => void>(() => {});

export const FollowProvider = FollowContext.Provider;

/** Follow the bottom, if the reader is pinned there, once what `deps` draws is on the page (before
 * it is painted, so a new line never shows below the fold for a frame). */
export function useFollowOutput(deps: DependencyList): void {
  const follow = useContext(FollowContext);
  useLayoutEffect(follow, [follow, ...deps]);
}

/** Follow the bottom, if the reader is pinned there, after something already drawn grew by itself
 * (an image that arrived and took its height). */
export function useFollow(): () => void {
  return useContext(FollowContext);
}
