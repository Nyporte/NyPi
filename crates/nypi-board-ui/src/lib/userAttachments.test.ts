// What the user attaches, as the page handles it: addresses, images, sizes, what the composer takes,
// when a paste is folded, names for clipboard images, and the draft kept between visits.
import { describe, expect, it } from "vitest";
import {
  admit,
  asPngName,
  attachmentUrl,
  EMPTY_DRAFT,
  formatBytes,
  isRasterImage,
  lineCount,
  MAX_ATTACHMENTS,
  MAX_UPLOAD_BYTES,
  needsPngConversion,
  parseDraft,
  pastedName,
  refusalText,
  serializeDraft,
  shouldFold,
  type Draft,
} from "./userAttachments";

const file = (name: string, size: number) => ({ name, size });

describe("where an attachment is served", () => {
  it("encodes the vault path whole", () => {
    expect(attachmentUrl("attachments/shot.png")).toBe("/api/attachment?path=attachments%2Fshot.png");
    expect(attachmentUrl("attachments/报告 v2 & final?.pdf")).toBe("/api/attachment?path=attachments%2F%E6%8A%A5%E5%91%8A%20v2%20%26%20final%3F.pdf");
  });
});

describe("which files are images", () => {
  it("shows only the five raster types the board serves inline", () => {
    for (const t of ["image/png", "image/jpeg", "image/gif", "image/webp", "image/bmp", "IMAGE/PNG", "image/png; charset=binary"]) expect(isRasterImage(t)).toBe(true);
    for (const t of ["image/svg+xml", "image/tiff", "image/heic", "application/pdf", "text/plain", "", null, undefined]) expect(isRasterImage(t)).toBe(false);
  });
  it("turns into PNG only a pasted image the board would not show", () => {
    expect(needsPngConversion("image/tiff")).toBe(true);
    expect(needsPngConversion("image/heic")).toBe(true);
    expect(needsPngConversion("image/png")).toBe(false);
    expect(needsPngConversion("image/jpeg")).toBe(false);
    expect(needsPngConversion("image/svg+xml")).toBe(false);
    expect(needsPngConversion("application/pdf")).toBe(false);
    expect(asPngName("screenshot-1.tiff")).toBe("screenshot-1.png");
    expect(asPngName("scan")).toBe("scan.png");
    expect(asPngName(".hidden")).toBe(".hidden.png");
  });
});

describe("sizes", () => {
  it("reads as bytes, kilobytes, and megabytes", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(812)).toBe("812 B");
    expect(formatBytes(1024)).toBe("1 KB");
    expect(formatBytes(3482)).toBe("3.4 KB");
    expect(formatBytes(150 * 1024)).toBe("150 KB");
    expect(formatBytes(1.5 * 1024 * 1024)).toBe("1.5 MB");
    expect(formatBytes(MAX_UPLOAD_BYTES)).toBe("20 MB");
    expect(formatBytes(3 * 1024 ** 3)).toBe("3 GB");
    expect(formatBytes(-1)).toBe("—");
    expect(formatBytes(Number.NaN)).toBe("—");
  });
});

describe("long pastes", () => {
  it("counts lines, a last line break not one more", () => {
    expect(lineCount("")).toBe(0);
    expect(lineCount("one")).toBe(1);
    expect(lineCount("one\ntwo\n")).toBe(2);
    expect(lineCount("a\r\nb\rc")).toBe(3);
  });
  it("folds past 3,000 characters or 50 lines, and not before", () => {
    expect(shouldFold("x".repeat(3000))).toBe(false);
    expect(shouldFold("x".repeat(3001))).toBe(true);
    expect(shouldFold(Array(50).fill("line").join("\n"))).toBe(false);
    expect(shouldFold(Array(51).fill("line").join("\n"))).toBe(true);
    expect(shouldFold("短句")).toBe(false);
  });
});

describe("what the composer takes", () => {
  it("takes files in order until the message holds eight", () => {
    const files = Array.from({ length: 5 }, (_, i) => file(`f${i}.png`, 10));
    const { take, refused } = admit(5, files);
    expect(take.map((f) => f.name)).toEqual(["f0.png", "f1.png", "f2.png"]);
    expect(refused.map((r) => [r.file.name, r.why])).toEqual([
      ["f3.png", "tooMany"],
      ["f4.png", "tooMany"],
    ]);
    expect(admit(MAX_ATTACHMENTS, [file("x", 1)]).take).toEqual([]);
  });
  it("refuses an empty file and one past 20 MB without counting them", () => {
    const { take, refused } = admit(7, [file("empty.txt", 0), file("big.mov", MAX_UPLOAD_BYTES + 1), file("ok.png", MAX_UPLOAD_BYTES)]);
    expect(take.map((f) => f.name)).toEqual(["ok.png"]);
    expect(refused.map((r) => r.why)).toEqual(["empty", "tooLarge"]);
  });
  it("says what it did not take in one line", () => {
    expect(refusalText([])).toBeNull();
    expect(refusalText([{ file: file("big.mov", 1), why: "tooLarge" }])).toBe("「big.mov」超过 20 MB");
    expect(
      refusalText([
        { file: file("a", 1), why: "tooLarge" },
        { file: file("b", 1), why: "tooLarge" },
        { file: file("c", 0), why: "empty" },
        { file: file("d", 1), why: "tooMany" },
      ]),
    ).toBe("2 个文件超过 20 MB；「c」是空文件；每条消息最多 8 个附件，1 个未添加");
  });
});

describe("clipboard images", () => {
  const at = new Date(2026, 11, 8, 9, 5, 7);
  it("keeps a real name and names a nameless one by when it was pasted", () => {
    expect(pastedName("diagram.png", "image/png", at)).toBe("diagram.png");
    expect(pastedName("image.png", "image/png", at)).toBe("screenshot-20261208-090507.png");
    expect(pastedName("", "image/jpeg", at)).toBe("screenshot-20261208-090507.jpg");
    expect(pastedName(null, "image/tiff", at)).toBe("screenshot-20261208-090507.tiff");
    expect(pastedName("blob", "weird/x-what?", at)).toBe("screenshot-20261208-090507.png");
  });
});

describe("the composer's draft", () => {
  const draft: Draft = {
    text: "看看这两份",
    device: "laptop",
    folder: "~/projects/site",
    attachments: [
      { attachment: { path: "attachments/shot.png", name: "shot.png", mimeType: "image/png", bytes: 2048 } },
      { attachment: { path: "attachments/pasted-text.txt", name: "pasted-text.txt", mimeType: "text/plain", bytes: 9000 }, pastedLines: 142 },
    ],
  };
  it("reads back what it wrote", () => {
    expect(parseDraft(serializeDraft(draft))).toEqual(draft);
  });
  it("reads an older page's draft, which had no files", () => {
    expect(parseDraft(JSON.stringify({ text: "hi", device: null, folder: "" }))).toEqual({ ...EMPTY_DRAFT, text: "hi" });
  });
  it("gives the empty draft for nothing or noise, and drops a malformed file", () => {
    expect(parseDraft(null)).toEqual(EMPTY_DRAFT);
    expect(parseDraft("{not json")).toEqual(EMPTY_DRAFT);
    expect(parseDraft("42")).toEqual(EMPTY_DRAFT);
    const odd = parseDraft(JSON.stringify({ text: 3, attachments: [{ attachment: { path: "attachments/a", name: "a" } }, "x", draft.attachments[0]] }));
    expect(odd).toEqual({ ...EMPTY_DRAFT, attachments: [draft.attachments[0]] });
  });
  it("keeps no more than a message may hold", () => {
    const many = Array.from({ length: 12 }, () => draft.attachments[0]);
    expect(parseDraft(JSON.stringify({ ...draft, attachments: many })).attachments).toHaveLength(MAX_ATTACHMENTS);
  });
});
