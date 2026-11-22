// The right drawer's state machine (spec §4.3): it opens by itself when the Principal or a worker
// starts running, stays shut for the rest of that run once the user closes it, and opens again on
// the next run after everything has gone idle. Pure, so it is tested without a DOM.

export type DrawerMode = "flight" | "inspector";

export interface DrawerState {
  open: boolean;
  mode: DrawerMode;
  /** The user closed it during this run; cleared once every plane is idle again. */
  dismissedForRun: boolean;
  /** Something was running at the last look. */
  running: boolean;
}

export const initialDrawer: DrawerState = { open: false, mode: "flight", dismissedForRun: false, running: false };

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
        return { ...state, running: true, open: true, mode: state.open ? state.mode : "flight" };
      }
      return { ...state, running: false, dismissedForRun: false };
    }
    case "toggle":
      if (state.open) return { ...state, open: false, dismissedForRun: state.running || state.dismissedForRun };
      return { ...state, open: true, dismissedForRun: false };
    case "close":
      return { ...state, open: false, dismissedForRun: state.running };
    case "inspect":
      return { ...state, open: true, mode: "inspector" };
    case "showFlight":
      return { ...state, open: true, mode: "flight" };
    case "escape":
      // Esc leaves the inspector for the flight while something runs, else closes it.
      if (!state.open || state.mode !== "inspector") return state;
      return state.running ? { ...state, mode: "flight" } : { ...state, open: false };
  }
}
