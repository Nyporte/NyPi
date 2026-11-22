// The right drawer (spec §4.3): Live Flight while things run, the Inspector when a step is chosen.
// Wide, it slides in beside the view and the view makes room; on a phone it is a sheet from below.
import { AnimatePresence, motion } from "framer-motion";
import { X } from "lucide-react";
import { useBoard } from "@/store";
import { useReducedMotion } from "@/lib/media";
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
  return <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain">{mode === "inspector" ? <Inspector /> : <LiveFlight />}</div>;
}

export function Drawer({ sheet }: { sheet?: boolean }) {
  const open = useBoard((s) => s.drawer.open);
  const send = useBoard((s) => s.drawerSend);
  const reduced = useReducedMotion();
  const spring = reduced ? { duration: 0 } : { type: "spring" as const, stiffness: 380, damping: 40, mass: 0.9 };

  if (sheet) {
    return (
      <AnimatePresence>
        {open && (
          <>
            <motion.div
              key="scrim"
              className="fixed inset-0 z-40 bg-black/25 backdrop-blur-[2px]"
              initial={{ opacity: 0 }}
              animate={{ opacity: 1 }}
              exit={{ opacity: 0 }}
              onClick={() => send({ type: "close" })}
            />
            <motion.aside
              key="sheet"
              role="dialog"
              aria-label="Live Flight"
              className="fixed inset-x-0 bottom-0 z-50 flex h-[88dvh] flex-col overflow-hidden rounded-t-[22px] bg-surface shadow-float"
              initial={{ y: "100%" }}
              animate={{ y: 0 }}
              exit={{ y: "100%" }}
              transition={spring}
              drag="y"
              dragConstraints={{ top: 0, bottom: 0 }}
              dragElastic={{ top: 0, bottom: 0.6 }}
              onDragEnd={(_, info) => {
                if (info.offset.y > 120 || info.velocity.y > 600) send({ type: "close" });
              }}
            >
              <div className="flex justify-center pb-1 pt-2">
                <span className="h-[5px] w-10 rounded-full bg-ink/15" />
              </div>
              <Header />
              <Body />
            </motion.aside>
          </>
        )}
      </AnimatePresence>
    );
  }

  return (
    <motion.aside
      initial={false}
      animate={{ width: open ? WIDTH : 0 }}
      transition={spring}
      className="relative shrink-0 overflow-hidden"
      aria-hidden={!open}
    >
      <div className="absolute inset-y-0 left-0 flex flex-col border-l bg-surface" style={{ width: WIDTH }}>
        {open && (
          <>
            <Header />
            <Body />
          </>
        )}
      </div>
    </motion.aside>
  );
}
