// The strip of files above the composer's words (decision D141): an image as a small square (a
// spinner while it uploads, the lightbox once it is in), any other file or a folded paste as a
// pill with its size or its lines, and a failed upload marked, to try again or take off. Shown only
// while there is something in it.
import clsx from "clsx";
import { CircleAlert, RotateCw, X } from "lucide-react";
import { Spinner } from "@/components/ui";
import { attachmentUrl, formatBytes, isRasterImage } from "@/lib/userAttachments";
import { useLightbox } from "./Lightbox";
import { isReady, type Item } from "./useAttachments";
import { fileIcon } from "./UserFiles";

/** The `×` in an item's corner: always there for a finger, under the pointer or the focus else. */
function Remove({ item, onRemove }: { item: Item; onRemove: (key: number) => void }) {
  return (
    <button
      type="button"
      onClick={() => onRemove(item.key)}
      aria-label={`移除 ${item.pasted ? "粘贴文本" : item.name}`}
      title="移除"
      className="absolute -right-1.5 -top-1.5 z-10 grid h-5 w-5 place-items-center rounded-full border border-canvas bg-ink text-canvas opacity-0 shadow-soft transition-opacity duration-150 focus-visible:opacity-100 group-hover/item:opacity-100 group-focus-within/item:opacity-100 hover-none:opacity-100"
    >
      <X className="h-3 w-3 stroke-[2.5]" />
    </button>
  );
}

function ImageItem({ item, onOpen, onRemove, onRetry }: { item: Item; onOpen: () => void; onRemove: (key: number) => void; onRetry: (key: number) => void }) {
  const src = item.preview ?? (item.attachment ? attachmentUrl(item.attachment.path) : null);
  const failed = item.state === "failed";
  return (
    <div className="group/item relative" title={failed ? item.error : item.name}>
      <button
        type="button"
        onClick={failed ? () => onRetry(item.key) : onOpen}
        disabled={item.state === "uploading"}
        aria-label={failed ? `重试上传 ${item.name}` : item.state === "uploading" ? `${item.name} 上传中` : `查看图片 ${item.name}`}
        className={clsx(
          "relative block h-14 w-14 overflow-hidden rounded-md border bg-sunken focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent/40",
          failed && "border-warn/50",
        )}
      >
        {src && <img src={src} alt="" draggable={false} className={clsx("h-full w-full object-cover transition-opacity duration-300", item.state !== "ready" && "opacity-60")} />}
        {item.state === "uploading" && (
          <span className="absolute inset-0 grid place-items-center bg-surface/30">
            <Spinner className="h-4 w-4" />
          </span>
        )}
        {failed && (
          <span className="absolute inset-0 grid place-items-center bg-warn/15 text-warn">
            <RotateCw className="h-4 w-4" />
          </span>
        )}
      </button>
      <Remove item={item} onRemove={onRemove} />
    </div>
  );
}

function FileItem({ item, onRemove, onRetry, onExpand }: { item: Item; onRemove: (key: number) => void; onRetry: (key: number) => void; onExpand: (key: number) => void }) {
  const Icon = fileIcon(item.pasted ? "pasted-text.txt" : item.name, item.mimeType);
  const failed = item.state === "failed";
  const what = item.pasted ? `粘贴文本 · ${item.pasted.lines} 行` : formatBytes(item.bytes);
  return (
    <div className="group/item relative" title={failed ? item.error : item.name}>
      <div className={clsx("flex h-14 max-w-[240px] items-center gap-2.5 rounded-md border bg-raised pl-2 pr-2.5", failed && "border-warn/50")}>
        <span className={clsx("grid h-9 w-9 shrink-0 place-items-center rounded-md", failed ? "bg-warn/10 text-warn" : "bg-ink/[0.05] text-ink-2")}>
          {item.state === "uploading" ? <Spinner className="h-4 w-4" /> : failed ? <CircleAlert className="h-4 w-4" /> : <Icon className="h-4 w-4" />}
        </span>
        <span className="min-w-0 flex-1">
          <span className="block truncate text-sm font-medium text-ink">{item.pasted ? "粘贴文本" : item.name}</span>
          <span className={clsx("num block truncate text-2xs", failed ? "text-warn" : "text-ink-3")}>
            {failed ? "上传失败" : item.state === "uploading" ? (item.pasted ? `${item.pasted.lines} 行 · 上传中` : "上传中…") : item.pasted ? `${item.pasted.lines} 行` : what}
          </span>
        </span>
        {failed ? (
          <button type="button" onClick={() => onRetry(item.key)} className="shrink-0 rounded-sm px-1.5 py-0.5 text-2xs font-medium text-ink-2 hover:bg-ink/[0.05] hover:text-ink">
            重试
          </button>
        ) : (
          item.pasted && (
            <button
              type="button"
              onClick={() => onExpand(item.key)}
              title="展开到输入框中编辑"
              className="shrink-0 rounded-sm px-1.5 py-0.5 text-2xs font-medium text-ink-2 hover:bg-ink/[0.05] hover:text-ink"
            >
              展开
            </button>
          )
        )}
      </div>
      <Remove item={item} onRemove={onRemove} />
    </div>
  );
}

export function ComposerFiles({ items, onRemove, onRetry, onExpand }: { items: readonly Item[]; onRemove: (key: number) => void; onRetry: (key: number) => void; onExpand: (key: number) => void }) {
  const open = useLightbox();
  if (!items.length) return null;
  // What the lightbox moves among: the images that are in.
  const images = items.filter((i) => isReady(i) && isRasterImage(i.mimeType));
  const gallery = images.map((i) => i.attachment!);
  return (
    <div className="flex flex-wrap gap-2 px-3.5 pt-3.5" role="list" aria-label="附件">
      {items.map((item) => (
        <div key={item.key} role="listitem" className="in-fade">
          {!item.pasted && (isRasterImage(item.mimeType) || (item.state !== "ready" && item.preview)) ? (
            <ImageItem item={item} onOpen={() => open(gallery, Math.max(0, images.indexOf(item)))} onRemove={onRemove} onRetry={onRetry} />
          ) : (
            <FileItem item={item} onRemove={onRemove} onRetry={onRetry} onExpand={onExpand} />
          )}
        </div>
      ))}
    </div>
  );
}
