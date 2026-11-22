// What an action came to, in a small card that leaves by itself.
import { AnimatePresence, motion } from "framer-motion";
import { CircleAlert, CircleCheck, X } from "lucide-react";
import { useBoard } from "@/store";

export function Toasts() {
  const toasts = useBoard((s) => s.toasts);
  const drop = useBoard((s) => s.dropToast);
  return (
    <div className="pointer-events-none fixed inset-x-0 bottom-[76px] z-50 flex flex-col items-center gap-2 px-4 md:bottom-5 md:right-5 md:left-auto md:items-end" aria-live="polite">
      <AnimatePresence initial={false}>
        {toasts.map((t) => (
          <motion.div
            key={t.id}
            layout
            initial={{ opacity: 0, y: 12, scale: 0.97 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 6, scale: 0.98, transition: { duration: 0.18 } }}
            transition={{ type: "spring", stiffness: 420, damping: 34 }}
            className="pointer-events-auto flex max-w-[380px] items-start gap-2.5 rounded-[12px] border bg-raised py-2.5 pl-3 pr-2 text-sm shadow-float"
            role={t.ok ? "status" : "alert"}
          >
            {t.ok ? <CircleCheck className="mt-px h-4 w-4 shrink-0 text-ok" /> : <CircleAlert className="mt-px h-4 w-4 shrink-0 text-err" />}
            <span className="flex-1 text-ink">{t.text}</span>
            <button type="button" className="rounded-[6px] p-0.5 text-ink-3 hover:bg-ink/[0.05] hover:text-ink" onClick={() => drop(t.id)} aria-label="Dismiss">
              <X className="h-3.5 w-3.5" />
            </button>
          </motion.div>
        ))}
      </AnimatePresence>
    </div>
  );
}
