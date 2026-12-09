// What the user attached, drawn in their bubble (decision D141): images as thumbnails that open in
// the lightbox (one shown whole up to 300×240, several as a grid of squares), every other file as a
// chip that downloads it. Images come from the board (`/api/attachment`), never a `blob:` address.
import clsx from "clsx";
import { File, FileArchive, FileCode, FileImage, FileSpreadsheet, FileText, TextQuote, type LucideIcon } from "lucide-react";
import { memo } from "react";
import type { UserAttachment } from "@/api/types";
import { attachmentUrl, formatBytes, isRasterImage } from "@/lib/userAttachments";
import { useFollow } from "./follow";
import { useLightbox } from "./Lightbox";

/** A long paste the composer folded into a file. */
export function isPastedText(name: string): boolean {
  return /^pasted-text(-\d+)?\.txt$/i.test(name);
}

const CODE = /\.(rs|ts|tsx|js|jsx|mjs|py|go|java|kt|swift|c|cc|cpp|h|hpp|rb|php|sh|zsh|toml|ya?ml|json|xml|html?|css|sql|lua)$/i;
const SHEET = /\.(csv|tsv|xlsx?|numbers|ods)$/i;
const ARCHIVE = /\.(zip|tar|gz|tgz|bz2|xz|7z|rar)$/i;

/** The icon that says what kind of file it is, by what the board read and then by its name. */
export function fileIcon(name: string, mimeType: string): LucideIcon {
  if (isPastedText(name)) return TextQuote;
  if (mimeType.startsWith("image/")) return FileImage;
  if (SHEET.test(name)) return FileSpreadsheet;
  if (CODE.test(name)) return FileCode;
  if (ARCHIVE.test(name)) return FileArchive;
  if (mimeType === "application/pdf" || mimeType.startsWith("text/") || /\.(md|txt|log|pdf|docx?|rtf|pages)$/i.test(name)) return FileText;
  return File;
}

/** A file's chip: its icon, its name, and its size; a download of it. */
export function FileChip({ file, className }: { file: UserAttachment; className?: string }) {
  const Icon = fileIcon(file.name, file.mimeType);
  const pasted = isPastedText(file.name);
  return (
    <a
      href={attachmentUrl(file.path)}
      download={file.name}
      title={`下载 ${file.name}`}
      className={clsx(
        "group/file inline-flex min-w-0 max-w-[260px] items-center gap-2.5 rounded-lg border bg-raised py-1.5 pl-1.5 pr-3 text-left transition-colors hover:bg-sunken focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent/40",
        className,
      )}
    >
      <span className="grid h-8 w-8 shrink-0 place-items-center rounded-md bg-ink/[0.05] text-ink-2">
        <Icon className="h-4 w-4" />
      </span>
      <span className="min-w-0">
        <span className="block truncate text-sm font-medium text-ink">{pasted ? "粘贴文本" : file.name}</span>
        <span className="num block text-2xs text-ink-3">{formatBytes(file.bytes)}</span>
      </span>
    </a>
  );
}

/** The files beneath (or instead of) the user's words, right-aligned with the bubble. */
export const BubbleFiles = memo(function BubbleFiles({ files, dim }: { files: readonly UserAttachment[]; dim?: boolean }) {
  const open = useLightbox();
  const follow = useFollow();
  const images = files.filter((f) => isRasterImage(f.mimeType));
  const others = files.filter((f) => !isRasterImage(f.mimeType));
  if (!files.length) return null;
  const single = images.length === 1;
  return (
    <div className={clsx("flex max-w-[82%] flex-col items-end gap-1.5 transition-opacity duration-300", dim && "opacity-70")}>
      {images.length > 0 && (
        <div className={clsx(single ? "flex" : "grid gap-1.5", images.length === 2 && "grid-cols-2", images.length > 2 && "grid-cols-3")} dir="ltr">
          {images.map((image, i) => (
            <button
              key={image.path}
              type="button"
              onClick={() => open(images, i)}
              aria-label={`查看图片 ${image.name}`}
              title={image.name}
              className={clsx(
                "group/img relative overflow-hidden border bg-sunken transition-[filter] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent/40",
                single ? "min-h-[72px] min-w-[72px] rounded-xl rounded-br-sm" : "h-24 w-24 rounded-lg sm:h-[116px] sm:w-[116px]",
              )}
            >
              <img
                src={attachmentUrl(image.path)}
                alt={image.name}
                // A square's size is set, so it may wait until it is near; one shown whole takes
                // its height only when it arrives, so it is fetched at once.
                loading={single ? "eager" : "lazy"}
                decoding="async"
                draggable={false}
                // It takes its height when it arrives: a reader at the bottom stays there.
                onLoad={single ? follow : undefined}
                className={clsx("block transition-[filter] duration-200 group-hover/img:brightness-[0.96]", single ? "h-auto max-h-[240px] w-auto max-w-[min(300px,100%)] object-contain" : "h-full w-full object-cover")}
              />
            </button>
          ))}
        </div>
      )}
      {others.length > 0 && (
        <div className="flex flex-wrap justify-end gap-1.5">
          {others.map((file) => (
            <FileChip key={file.path} file={file} />
          ))}
        </div>
      )}
    </div>
  );
});
