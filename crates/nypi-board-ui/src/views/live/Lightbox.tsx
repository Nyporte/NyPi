// An image the user attached, at its full size over the page (decision D141): from a bubble of the
// conversation or the composer's strip. Escape, the backdrop, or the close button closes it; the
// arrows move between the images it was opened among; the focus stays inside while it is open and
// goes back where it was after. One per Live view, opened through `useLightbox`.
import { ChevronLeft, ChevronRight, Download, X } from "lucide-react";
import { createContext, useCallback, useContext, useEffect, useRef } from "react";
import type { UserAttachment } from "@/api/types";
import { attachmentUrl, formatBytes } from "@/lib/userAttachments";

/** Open the lightbox on `list[index]`. */
export type OpenLightbox = (list: readonly UserAttachment[], index: number) => void;

const LightboxContext = createContext<OpenLightbox>(() => {});

export const LightboxProvider = LightboxContext.Provider;

export function useLightbox(): OpenLightbox {
  return useContext(LightboxContext);
}

export interface Shown {
  list: readonly UserAttachment[];
  index: number;
}

const FOCUSABLE = "a[href], button:not([disabled])";

export function Lightbox({ shown, onIndex, onClose }: { shown: Shown; onIndex: (index: number) => void; onClose: () => void }) {
  const { list, index } = shown;
  const image = list[index];
  const dialog = useRef<HTMLDivElement>(null);
  const closeButton = useRef<HTMLButtonElement>(null);
  const many = list.length > 1;
  const move = useCallback((step: number) => onIndex((index + step + list.length) % list.length), [index, list.length, onIndex]);

  // The focus comes in once, when it opens, and goes back when it closes.
  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    closeButton.current?.focus();
    return () => before?.focus?.();
  }, []);

  // Taken first (capture), so Escape closes this and nothing beneath it.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      } else if (many && (e.key === "ArrowLeft" || e.key === "ArrowRight")) {
        e.preventDefault();
        move(e.key === "ArrowLeft" ? -1 : 1);
      } else if (e.key === "Tab" && dialog.current) {
        const all = Array.from(dialog.current.querySelectorAll<HTMLElement>(FOCUSABLE));
        if (!all.length) return;
        const first = all[0];
        const last = all[all.length - 1];
        const inside = dialog.current.contains(document.activeElement);
        if (e.shiftKey && (document.activeElement === first || !inside)) {
          e.preventDefault();
          last.focus();
        } else if (!e.shiftKey && (document.activeElement === last || !inside)) {
          e.preventDefault();
          first.focus();
        }
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [many, move, onClose]);

  if (!image) return null;
  const url = attachmentUrl(image.path);
  const round = "grid h-9 w-9 place-items-center rounded-full text-white/75 transition-colors hover:bg-white/10 hover:text-white focus-visible:bg-white/10 focus-visible:text-white focus-visible:outline-none";
  return (
    <div
      ref={dialog}
      role="dialog"
      aria-modal="true"
      aria-label={`图片：${image.name}`}
      className="in-fade fixed inset-0 z-50 flex flex-col bg-black/90 backdrop-blur-md pb-[env(safe-area-inset-bottom)] pt-[env(safe-area-inset-top)]"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="flex shrink-0 items-center gap-3 px-4 py-3 text-white" onClick={(e) => e.target === e.currentTarget && onClose()}>
        <div className="min-w-0 flex-1">
          <p className="truncate text-sm font-medium text-white/90" title={image.name}>
            {image.name}
          </p>
          <p className="num text-2xs text-white/55">
            {formatBytes(image.bytes)}
            {many && ` · ${index + 1} / ${list.length}`}
          </p>
        </div>
        <a href={url} download={image.name} className={round} aria-label="下载" title="下载">
          <Download className="h-4 w-4" />
        </a>
        <button ref={closeButton} type="button" onClick={onClose} className={round} aria-label="关闭" title="关闭 (Esc)">
          <X className="h-[18px] w-[18px]" />
        </button>
      </div>
      <div className="relative flex min-h-0 flex-1 items-center justify-center px-4 pb-6 md:px-16" onClick={(e) => e.target === e.currentTarget && onClose()}>
        <img key={image.path} src={url} alt={image.name} className="in-fade max-h-full max-w-full select-none rounded-md object-contain shadow-float" draggable={false} />
        {many && (
          <>
            <button type="button" onClick={() => move(-1)} className={`${round} absolute left-3 top-1/2 -translate-y-1/2 bg-black/30 md:left-5`} aria-label="上一张">
              <ChevronLeft className="h-5 w-5" />
            </button>
            <button type="button" onClick={() => move(1)} className={`${round} absolute right-3 top-1/2 -translate-y-1/2 bg-black/30 md:right-5`} aria-label="下一张">
              <ChevronRight className="h-5 w-5" />
            </button>
          </>
        )}
      </div>
    </div>
  );
}
