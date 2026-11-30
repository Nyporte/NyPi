// The right drawer (spec §4.3): Live Flight while things run, the Inspector when a step is chosen.
// Wide, it slides in beside the view and the view makes room once (its width is not animated: that
// would lay the whole conversation out again on every frame); on a phone it is a sheet from below,
// a modal dialog dragged down by its handle.
import clsx from "clsx";
import { X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useBoard } from "@/store";
import { usePresence } from "@/lib/presence";
import { Inspector } from "./Inspector";
import { LiveFlight } from "./LiveFlight";

const WIDTH = 432;

function Header() {
  const mode = useBoard((s) => s.drawer.mode);
  const send = useBoard((s) => s.drawerSend);
  const hasTarget = useBoard((s) => !!s.inspector);
  return (
    <div className="flex h-[52px] shrink-0 items-center gap-2 border-b px-3">
      <div className="segmented">
        <button type="button" aria-pressed={mode === "flight"} onClick={() => send({ type: "showFlight" })}>
          Live Flight
        </button>
        <button type="button" aria-pressed={mode === "inspector"} onClick={() => send({ type: "inspect" })} disabled={!hasTarget}>
          Inspector
        </button>
      </div>
      <span className="flex-1" />
      <span className="kbd hidden md:inline-flex">⌘\</span>
      <button type="button" className="btn btn-quiet btn-icon btn-sm" onClick={() => send({ type: "close" })} aria-label="Close the drawer">
        <X className="h-4 w-4" />
      </button>
    </div>
  );
}

function Body() {
  const mode = useBoard((s) => s.drawer.mode);
  // A new target opens at its top, not where the last one was scrolled to.
  const seq = useBoard((s) => s.inspectSeq);
  return (
    <div key={mode === "inspector" ? `i${seq}` : "flight"} className="min-h-0 flex-1 overflow-y-auto overscroll-contain">
      {mode === "inspector" ? <Inspector /> : <LiveFlight />}
    </div>
  );
}

/** The sheet's drag by its handle: how far down it is pulled now, and the handlers. Let go past
 * 120px, or flicked down, it closes; otherwise it springs back (index.css transition). */
function useSheetDrag(onClose: () => void) {
  const [pulled, setPulled] = useState(0);
  const from = useRef<{ y: number; at: number } | null>(null);
  return {
    pulled,
    dragging: from.current !== null,
    handle: {
      onPointerDown: (e: React.PointerEvent) => {
        e.currentTarget.setPointerCapture(e.pointerId);
        from.current = { y: e.clientY, at: performance.now() };
        setPulled(0);
      },
      onPointerMove: (e: React.PointerEvent) => {
        if (from.current) setPulled(Math.max(0, e.clientY - from.current.y));
      },
      onPointerUp: (e: React.PointerEvent) => {
        const start = from.current;
        from.current = null;
        if (!start) return;
        const distance = Math.max(0, e.clientY - start.y);
        const speed = distance / Math.max(1, performance.now() - start.at);
        setPulled(0);
        if (distance > 120 || speed > 0.6) onClose();
      },
      onPointerCancel: () => {
        from.current = null;
        setPulled(0);
      },
    },
  };
}

export function Drawer({ sheet }: { sheet?: boolean }) {
  const open = useBoard((s) => s.drawer.open);
  const mode = useBoard((s) => s.drawer.mode);
  const send = useBoard((s) => s.drawerSend);
  const panel = useRef<HTMLElement>(null);
  const { mounted, leaving } = usePresence(open, 220);
  const drag = useSheetDrag(() => send({ type: "close" }));
  // The sheet takes the focus while open and gives it back where it was when it closes.
  useEffect(() => {
    if (!sheet || !open) return;
    const before = document.activeElement as HTMLElement | null;
    window.setTimeout(() => panel.current?.focus(), 0);
    return () => before?.focus?.();
  }, [sheet, open]);

  if (sheet) {
    if (!mounted) return null;
    return (
      <>
        <div className={clsx("fixed inset-0 z-40 bg-black/30", leaving ? "out-fade" : "in-fade")} onClick={() => send({ type: "close" })} />
        <aside
          ref={panel}
          tabIndex={-1}
          role="dialog"
          aria-modal="true"
          aria-label={mode === "inspector" ? "Inspector" : "Live Flight"}
          className={clsx(
            "fixed inset-x-0 bottom-0 z-50 flex h-[88dvh] flex-col overflow-hidden rounded-t-xl bg-surface pb-[env(safe-area-inset-bottom)] shadow-float outline-none",
            leaving ? "out-sheet" : "in-sheet",
            !drag.dragging && "transition-transform duration-200 ease-out",
          )}
          style={drag.pulled ? { transform: `translateY(${drag.pulled}px)` } : undefined}
        >
          {/* Dragged from here only: scrolling what is inside never tugs the sheet. */}
          <div className="flex cursor-grab touch-none justify-center pb-2 pt-2.5" {...drag.handle}>
            <span className="h-[5px] w-10 rounded-full bg-ink/15" />
          </div>
          <Header />
          <Body />
        </aside>
      </>
    );
  }

  return (
    <aside className="relative shrink-0 overflow-hidden" style={{ width: open ? WIDTH : 0 }} aria-hidden={!open} aria-label={mode === "inspector" ? "Inspector" : "Live Flight"}>
      {open && (
        <div className="in-side absolute inset-y-0 left-0 flex flex-col border-l bg-surface" style={{ width: WIDTH }}>
          <Header />
          <Body />
        </div>
      )}
    </aside>
  );
}
