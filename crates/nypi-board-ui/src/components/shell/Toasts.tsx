// What an action came to, in a small card that leaves by itself: at the bottom right on a wide
// screen, at the top on a phone (the bottom there is the box the user types in).
import { CircleAlert, CircleCheck, X } from "lucide-react";
import { useBoard } from "@/store";

export function Toasts() {
  const toasts = useBoard((s) => s.toasts);
  const drop = useBoard((s) => s.dropToast);
  return (
    <div className="pointer-events-none fixed inset-x-0 top-[calc(env(safe-area-inset-top)+60px)] z-50 flex flex-col items-center gap-2 px-4 min-[900px]:bottom-5 min-[900px]:left-auto min-[900px]:right-5 min-[900px]:top-auto min-[900px]:items-end" aria-live="polite">
      {toasts.map((t) => (
          <div
            key={t.id}
            className="in-up pointer-events-auto flex max-w-[380px] items-start gap-2.5 rounded-md border bg-raised py-2.5 pl-3 pr-2 text-sm shadow-float"
            role={t.ok ? "status" : "alert"}
          >
            {t.ok ? <CircleCheck className="mt-px h-4 w-4 shrink-0 text-ok" /> : <CircleAlert className="mt-px h-4 w-4 shrink-0 text-err" />}
            <span className="min-w-0 flex-1 text-ink">
              {t.text}
              {t.detail && <span className="mt-1 block break-words font-mono text-2xs text-ink-3">{t.detail}</span>}
            </span>
            <button type="button" className="rounded-sm p-0.5 text-ink-3 hover:bg-ink/[0.05] hover:text-ink" onClick={() => drop(t.id)} aria-label="关闭">
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        ))}
    </div>
  );
}
