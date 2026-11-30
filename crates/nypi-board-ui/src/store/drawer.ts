// The right drawer's state machine (spec §4.3): it opens by itself when the Principal or a worker
// starts running, stays shut for the rest of that run once the user closes it, and opens again on
// the next run after everything has gone idle. One it opened by itself on Live Flight closes by
// itself when the run is over: an empty "All quiet" is no reason to keep a third of the screen.
// Pure, so it is tested without a DOM.

export type DrawerMode = "flight" | "inspector";

export interface DrawerState {
  open: boolean;
  mode: DrawerMode;
  /** The user closed it during this run; cleared once every plane is idle again. */
  dismissedForRun: boolean;
  /** Something was running at the last look. */
  running: boolean;
  /** It is open because a run opened it, not because the user did. */
  auto: boolean;
}

export const initialDrawer: DrawerState = { open: false, mode: "flight", dismissedForRun: false, running: false, auto: false };

export type DrawerEvent =
  /** `auto` false (a phone, where the drawer is a sheet over the composer) keeps it shut. */
  | { type: "activity"; running: boolean; auto?: boolean }
  | { type: "toggle" }
  | { type: "close" }
  | { type: "inspect" }
  | { type: "showFlight" }
  | { type: "escape" };

export function drawerReduce(state: DrawerState, event: DrawerEvent): DrawerState {
  switch (event.type) {
    case "activity": {
      if (event.running === state.running) return state;
      if (event.running) {
        // From all idle to running: a new run.
        if (state.dismissedForRun || event.auto === false) return { ...state, running: true };
        if (state.open) return { ...state, running: true };
        return { ...state, running: true, open: true, mode: "flight", auto: true };
      }
      if (state.open && state.auto && state.mode === "flight") return { ...state, running: false, dismissedForRun: false, open: false, auto: false };
      return { ...state, running: false, dismissedForRun: false };
    }
    case "toggle":
      if (state.open) return { ...state, open: false, auto: false, dismissedForRun: state.running || state.dismissedForRun };
      return { ...state, open: true, auto: false, dismissedForRun: false };
    case "close":
      return { ...state, open: false, auto: false, dismissedForRun: state.running };
    case "inspect":
      return { ...state, open: true, mode: "inspector", auto: false };
    case "showFlight":
      return { ...state, open: true, mode: "flight", auto: false };
    case "escape":
      // Esc leaves the inspector for the flight while something runs, else closes the drawer
      // (for the rest of the run, as the close button does).
      if (!state.open) return state;
      if (state.mode === "inspector" && state.running) return { ...state, mode: "flight" };
      return { ...state, open: false, auto: false, dismissedForRun: state.running };
  }
}
