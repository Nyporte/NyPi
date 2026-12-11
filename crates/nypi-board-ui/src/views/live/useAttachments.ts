// The files in the composer (decision D141): each uploaded as soon as it is attached, shown while it
// goes, kept when it is in, and kept (with the reason) when it failed, so it can be tried again or
// taken off. What the composer takes is decided here, synchronously, from one list (`held`), so two
// drops in one moment never hold more than a message may. Uploads stop when their file is taken
// off and when the composer goes.
import { useCallback, useEffect, useRef, useState } from "react";
import { uploadAttachment } from "@/api/client";
import type { UserAttachment } from "@/api/types";
import { useBoard } from "@/store";
import {
  admit,
  asPngName,
  isRasterImage,
  type KeptAttachment,
  lineCount,
  MAX_ATTACHMENTS,
  needsPngConversion,
  PREVIEW_BYTES,
  pastedName,
  refusalText,
} from "@/lib/userAttachments";

export interface Item {
  key: number;
  state: "uploading" | "ready" | "failed";
  name: string;
  /** What the board read from the bytes once it is in; the browser's guess before. */
  mimeType: string;
  bytes: number;
  attachment?: UserAttachment;
  /** A `data:` preview of an image read while it uploads (the page may show no `blob:` address). */
  preview?: string;
  /** A long paste folded into a file: its lines, and its words while this page holds them. */
  pasted?: { lines: number; text?: string };
  /** Kept until the file is in, to try again. */
  file?: Blob;
  error?: string;
}

export type ReadyItem = Item & { state: "ready"; attachment: UserAttachment };

export const isReady = (item: Item): item is ReadyItem => item.state === "ready" && !!item.attachment;

let itemSeq = 0;

function fromKept(kept: KeptAttachment): Item {
  const a = kept.attachment;
  return { key: ++itemSeq, state: "ready", name: a.name, mimeType: a.mimeType, bytes: a.bytes, attachment: a, ...(kept.pastedLines !== undefined ? { pasted: { lines: kept.pastedLines } } : {}) };
}

/** A small image read as a `data:` address, for its thumbnail while it uploads; null for anything else. */
function readPreview(file: Blob): Promise<string | null> {
  if (!isRasterImage(file.type) || file.size > PREVIEW_BYTES || typeof FileReader === "undefined") return Promise.resolve(null);
  return new Promise((resolve) => {
    const reader = new FileReader();
    reader.onload = () => resolve(typeof reader.result === "string" ? reader.result : null);
    reader.onerror = () => resolve(null);
    reader.readAsDataURL(file);
  });
}

/** A pasted image the board would not show (macOS pastes TIFF) drawn again as PNG, when the browser
 * can draw it; null when it cannot. */
async function toPng(image: Blob): Promise<Blob | null> {
  try {
    const bitmap = await createImageBitmap(image);
    const canvas = document.createElement("canvas");
    canvas.width = bitmap.width;
    canvas.height = bitmap.height;
    canvas.getContext("2d")?.drawImage(bitmap, 0, 0);
    bitmap.close();
    return await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
  } catch {
    return null;
  }
}

export function useAttachments(initial: readonly KeptAttachment[]) {
  const toast = useBoard((s) => s.toast);
  const [items, setItems] = useState<Item[]>(() => initial.map(fromKept));
  // The list as it is now, written with every change, so what is taken is judged on the latest.
  const held = useRef(items);
  const uploads = useRef(new Map<number, AbortController>());
  const live = useRef(true);

  const commit = useCallback((change: (list: Item[]) => Item[]) => {
    const next = change(held.current);
    if (next === held.current) return;
    held.current = next;
    setItems(next);
  }, []);

  const patch = useCallback((key: number, change: Partial<Item>) => commit((list) => (list.some((i) => i.key === key) ? list.map((i) => (i.key === key ? { ...i, ...change } : i)) : list)), [commit]);

  useEffect(() => {
    live.current = true;
    const running = uploads.current;
    return () => {
      live.current = false;
      for (const abort of running.values()) abort.abort();
      running.clear();
    };
  }, []);

  const start = useCallback(
    async (key: number, file: Blob, name: string) => {
      const abort = new AbortController();
      uploads.current.set(key, abort);
      const result = await uploadAttachment(file, name, abort.signal);
      if (uploads.current.get(key) === abort) uploads.current.delete(key);
      if (!live.current || result.ok === false && result.aborted) return;
      if (result.ok) {
        const a = result.attachment;
        patch(key, { state: "ready", attachment: a, name: a.name, mimeType: a.mimeType, bytes: a.bytes, file: undefined, error: undefined });
      } else {
        patch(key, { state: "failed", error: result.message });
        toast(false, `「${name}」${result.message}`, result.detail);
      }
    },
    [patch, toast],
  );

  /** Attach files: those the message has room for, each uploaded at once. Returns how many it took. */
  const attach = useCallback(
    (files: readonly File[], pasted?: { lines: number; text: string }): number => {
      const { take, refused } = admit(held.current.filter((i) => i.state !== "failed").length, files);
      const said = refusalText(refused);
      if (said) toast(false, said);
      if (!take.length) return 0;
      const added: Item[] = take.map((file) => ({
        key: ++itemSeq,
        state: "uploading",
        name: file.name || "attachment",
        mimeType: file.type,
        bytes: file.size,
        file,
        ...(pasted ? { pasted } : {}),
      }));
      commit((list) => [...list, ...added]);
      for (const item of added) {
        void readPreview(item.file!).then((preview) => preview && live.current && patch(item.key, { preview }));
        void start(item.key, item.file!, item.name);
      }
      return added.length;
    },
    [commit, patch, start, toast],
  );

  /** Attach what was pasted: images named when they have no name of their own, and a type the board
   * would not show drawn again as PNG. */
  const attachPasted = useCallback(
    async (files: readonly File[]) => {
      const now = new Date();
      const named = await Promise.all(
        files.map(async (file) => {
          const name = file.type.startsWith("image/") ? pastedName(file.name, file.type, now) : file.name || "pasted";
          if (needsPngConversion(file.type)) {
            const png = await toPng(file);
            if (png) return new File([png], asPngName(name), { type: "image/png" });
          }
          return name === file.name ? file : new File([file], name, { type: file.type });
        }),
      );
      if (live.current) attach(named);
    },
    [attach],
  );

  /** Fold a long paste into a text file. False when the message has no room for it (it is then
   * pasted as words). */
  const fold = useCallback(
    (text: string): boolean => {
      if (held.current.filter((i) => i.state !== "failed").length >= MAX_ATTACHMENTS) return false;
      const file = new File([text], "pasted-text.txt", { type: "text/plain" });
      return attach([file], { lines: lineCount(text), text }) > 0;
    },
    [attach],
  );

  const remove = useCallback(
    (key: number) => {
      uploads.current.get(key)?.abort();
      uploads.current.delete(key);
      commit((list) => list.filter((i) => i.key !== key));
    },
    [commit],
  );

  const retry = useCallback(
    (key: number) => {
      const item = held.current.find((i) => i.key === key);
      if (!item?.file || item.state !== "failed") return;
      patch(key, { state: "uploading", error: undefined });
      void start(key, item.file, item.name);
    },
    [patch, start],
  );

  /** Take the ready files out to send them; they come back with `restore` if the send fails. */
  const takeReady = useCallback((): ReadyItem[] => {
    const ready = held.current.filter(isReady);
    if (ready.length) commit((list) => list.filter((i) => !isReady(i)));
    return ready;
  }, [commit]);

  /** Put back files a failed send took, unless new ones were attached meanwhile. */
  const restore = useCallback(
    (sent: readonly ReadyItem[]) => {
      if (!sent.length) return;
      commit((list) => (list.some((i) => i.state !== "failed") ? list : [...sent, ...list]));
    },
    [commit],
  );

  return { items, attach, attachPasted, fold, remove, retry, takeReady, restore };
}
