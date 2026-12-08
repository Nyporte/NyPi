// The right drawer's state machine (spec §4.3): it opens and closes only when the user asks. Nothing
// a plane does opens it, shuts it, or changes its width, so the conversation never reflows under
// someone reading it; what runs is shown by the top bar's capsules and the drawer switch's dot.
// Pure, so it is tested without a DOM.

export type DrawerMode = "flight" | "inspector";

export interface DrawerState {
  open: boolean;
  mode: DrawerMode;
}

export const initialDrawer: DrawerState = { open: false, mode: "flight" };

export type DrawerEvent =
  /** The switch or ⌘\: open on what it last showed, or close. */
  | { type: "toggle" }
  | { type: "close" }
  /** A turn, span, attachment, or citation was chosen: the Inspector. */
  | { type: "inspect" }
  /** A running plane's capsule, or the drawer's own tab: Live Flight. */
  | { type: "showFlight" }
  | { type: "escape" };

export function drawerReduce(state: DrawerState, event: DrawerEvent): DrawerState {
  switch (event.type) {
    case "toggle":
      return { ...state, open: !state.open };
    case "close":
    case "escape":
      return state.open ? { ...state, open: false } : state;
    case "inspect":
      return state.open && state.mode === "inspector" ? state : { open: true, mode: "inspector" };
    case "showFlight":
      return state.open && state.mode === "flight" ? state : { open: true, mode: "flight" };
  }
}
