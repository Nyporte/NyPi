// What the user attaches to a message (decision D141), as the page handles it before and after it
// is sent: where the board serves a file back, which files the page may show as images, how big a
// file reads, which files the composer may take (eight a message, 20 MB each, as the board allows),
// when a long paste is folded into a text file, the name of a clipboard image that has none, and
// the composer's draft as it is kept between visits. No `blob:` address anywhere: the page's
// Content-Security-Policy allows only its own images and `data:`.
import type { UserAttachment } from "@/api/types";

/** At most this many files a message (the board's `attachments::MAX_PER_MESSAGE`). */
export const MAX_ATTACHMENTS = 8;

/** At most this many bytes a file (the board's `attachments::MAX_UPLOAD_BYTES`). */
export const MAX_UPLOAD_BYTES = 20 * 1024 * 1024;

/** A paste longer than this many characters, or lines, is folded into a text file. */
export const FOLD_CHARS = 3000;
export const FOLD_LINES = 50;

/** A preview read while an image uploads is kept only for an image at most this big. */
export const PREVIEW_BYTES = 4 * 1024 * 1024;

/** The types the board serves inline, read from the bytes (`attachments::is_raster_image`). */
const RASTER = new Set(["image/png", "image/jpeg", "image/gif", "image/webp", "image/bmp"]);

/** Where the board serves an attachment back: inline for a raster image, as a download else. */
export function attachmentUrl(path: string): string {
  return `/api/attachment?path=${encodeURIComponent(path)}`;
}

/** Whether a type is one the page shows as an image (the board's word, or a file's before upload). */
export function isRasterImage(mimeType: string | null | undefined): boolean {
  return !!mimeType && RASTER.has(mimeType.toLowerCase().split(";")[0].trim());
}

/** A size as people read it: `812 B`, `3.4 KB`, `18 MB`. */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "—";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const units = ["KB", "MB", "GB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  // One decimal while it says something (under ten), none after.
  const shown = value < 10 ? Math.round(value * 10) / 10 : Math.round(value);
  return `${shown} ${units[unit]}`;
}

/** How many lines a text has, a last line break not counting as one more. */
export function lineCount(text: string): number {
  if (!text) return 0;
  return text.replace(/(\r\n|\r|\n)$/, "").split(/\r\n|\r|\n/).length;
}

/** Whether a paste is long enough to be folded into a text file rather than put in the box. */
export function shouldFold(text: string): boolean {
  return text.length > FOLD_CHARS || lineCount(text) > FOLD_LINES;
}

/** Why a file is not taken, in the page's words. */
export type Refusal = "tooMany" | "tooLarge" | "empty";

/** Which of `files` the composer takes, holding `held` already: in order, until the message is
 * full, each with something in it and no larger than the board takes. */
export function admit<F extends { size: number }>(held: number, files: readonly F[]): { take: F[]; refused: { file: F; why: Refusal }[] } {
  const take: F[] = [];
  const refused: { file: F; why: Refusal }[] = [];
  for (const file of files) {
    if (file.size <= 0) refused.push({ file, why: "empty" });
    else if (file.size > MAX_UPLOAD_BYTES) refused.push({ file, why: "tooLarge" });
    else if (held + take.length >= MAX_ATTACHMENTS) refused.push({ file, why: "tooMany" });
    else take.push(file);
  }
  return { take, refused };
}

/** What the page says of files it did not take: one line, the first reason of each kind. */
export function refusalText(refused: readonly { file: { name: string }; why: Refusal }[]): string | null {
  if (!refused.length) return null;
  const parts: string[] = [];
  const large = refused.filter((r) => r.why === "tooLarge");
  const empty = refused.filter((r) => r.why === "empty");
  const many = refused.filter((r) => r.why === "tooMany");
  if (large.length) parts.push(large.length === 1 ? `「${large[0].file.name}」超过 20 MB` : `${large.length} 个文件超过 20 MB`);
  if (empty.length) parts.push(empty.length === 1 ? `「${empty[0].file.name}」是空文件` : `${empty.length} 个空文件`);
  if (many.length) parts.push(`每条消息最多 ${MAX_ATTACHMENTS} 个附件，${many.length} 个未添加`);
  return parts.join("；");
}

/** A clipboard image's own name when it has a real one; a browser's stand-in (`image.png`) or none
 * gives `screenshot-<local time>.<ext>`. */
export function pastedName(name: string | null | undefined, mimeType: string, now: Date = new Date()): string {
  const given = (name ?? "").trim();
  if (given && !/^image\.\w+$/i.test(given) && given.toLowerCase() !== "blob") return given;
  const p = (n: number) => String(n).padStart(2, "0");
  const stamp = `${now.getFullYear()}${p(now.getMonth() + 1)}${p(now.getDate())}-${p(now.getHours())}${p(now.getMinutes())}${p(now.getSeconds())}`;
  return `screenshot-${stamp}.${extensionOf(mimeType)}`;
}

function extensionOf(mimeType: string): string {
  const sub = mimeType.toLowerCase().split("/")[1]?.split(";")[0] ?? "";
  if (sub === "jpeg") return "jpg";
  if (sub === "svg+xml") return "svg";
  return /^[a-z0-9]{1,5}$/.test(sub) ? sub : "png";
}

/** A pasted image whose type the board would not show (macOS pastes TIFF): turned into PNG when the
 * browser can draw it; a standard type is never encoded again. */
export function needsPngConversion(mimeType: string): boolean {
  return mimeType.toLowerCase().startsWith("image/") && !isRasterImage(mimeType) && !mimeType.toLowerCase().startsWith("image/svg");
}

/** A name with its extension made `.png`. */
export function asPngName(name: string): string {
  const dot = name.lastIndexOf(".");
  return `${dot > 0 ? name.slice(0, dot) : name}.png`;
}

/** A ready attachment as the composer keeps it: the board's record, and, for a folded paste, how
 * many lines it has (its words are read back from the board when it is unfolded). */
export interface KeptAttachment {
  attachment: UserAttachment;
  pastedLines?: number;
}

/** The composer's draft, kept for the tab's life. */
export interface Draft {
  /** The decision addressed by this tab’s draft. */
  replyTo?: string;
  text: string;
  device: string | null;
  folder: string;
  attachments: KeptAttachment[];
}

export const EMPTY_DRAFT: Draft = { text: "", device: null, folder: "", attachments: [] };

/** A draft as stored. */
export function serializeDraft(draft: Draft): string {
  return JSON.stringify(draft);
}

/** A stored draft, or the empty one: anything that does not read as a draft (an older page's, or a
 * value edited by hand) gives what it can, and never a malformed attachment. */
export function parseDraft(raw: string | null): Draft {
  if (!raw) return EMPTY_DRAFT;
  let kept: unknown;
  try {
    kept = JSON.parse(raw);
  } catch {
    return EMPTY_DRAFT;
  }
  if (!kept || typeof kept !== "object") return EMPTY_DRAFT;
  const k = kept as Record<string, unknown>;
  const attachments = Array.isArray(k.attachments) ? k.attachments.flatMap(keptAttachment).slice(0, MAX_ATTACHMENTS) : [];
  return {
    ...(typeof k.replyTo === "string" ? { replyTo: k.replyTo } : {}),
    text: typeof k.text === "string" ? k.text : "",
    device: typeof k.device === "string" ? k.device : null,
    folder: typeof k.folder === "string" ? k.folder : "",
    attachments,
  };
}

function keptAttachment(value: unknown): KeptAttachment[] {
  if (!value || typeof value !== "object") return [];
  const v = value as Record<string, unknown>;
  const a = v.attachment as Record<string, unknown> | undefined;
  if (!a || typeof a.path !== "string" || typeof a.name !== "string" || typeof a.mimeType !== "string" || typeof a.bytes !== "number") return [];
  const attachment: UserAttachment = { path: a.path, name: a.name, mimeType: a.mimeType, bytes: a.bytes };
  return [typeof v.pastedLines === "number" ? { attachment, pastedLines: v.pastedLines } : { attachment }];
}
