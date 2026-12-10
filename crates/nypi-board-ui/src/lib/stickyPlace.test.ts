import { describe, expect, it } from "vitest";
import { DRAFT_KEY, loadDraft, parsePlace, PLACE_KEY, rememberPlace, saveDraft, type Store } from "./stickyPlace";
import { EMPTY_DRAFT, serializeDraft } from "./userAttachments";

function memory(entries: Record<string, string> = {}): Store & { data: Map<string, string> } {
  const data = new Map(Object.entries(entries));
  return {
    data,
    getItem: (k) => data.get(k) ?? null,
    setItem: (k, v) => void data.set(k, v),
    removeItem: (k) => void data.delete(k),
  };
}

const refusing: Store = {
  getItem: () => {
    throw new Error("denied");
  },
  setItem: () => {
    throw new Error("denied");
  },
  removeItem: () => {
    throw new Error("denied");
  },
};

const place = (device: string | null, folder: string) => JSON.stringify({ device, folder });

describe("loadDraft", () => {
  it("opens a fresh tab at the place last chosen", () => {
    const draft = loadDraft(memory(), memory({ [PLACE_KEY]: place("mini", "~/code/site") }));
    expect(draft).toEqual({ ...EMPTY_DRAFT, device: "mini", folder: "~/code/site" });
  });

  it("keeps the tab's own draft and place over the one kept for new tabs", () => {
    const session = memory({ [DRAFT_KEY]: serializeDraft({ ...EMPTY_DRAFT, text: "hi", device: null, folder: "" }) });
    const draft = loadDraft(session, memory({ [PLACE_KEY]: place("mini", "~/code/site") }));
    expect(draft).toEqual({ ...EMPTY_DRAFT, text: "hi" });
  });

  it("opens anywhere when nothing is kept, or the stores refuse", () => {
    expect(loadDraft(memory(), memory())).toEqual(EMPTY_DRAFT);
    expect(loadDraft(refusing, refusing)).toEqual(EMPTY_DRAFT);
    expect(loadDraft(null, null)).toEqual(EMPTY_DRAFT);
    expect(loadDraft(memory(), memory({ [PLACE_KEY]: "{not json" }))).toEqual(EMPTY_DRAFT);
  });
});

describe("saveDraft and rememberPlace", () => {
  it("keeps the draft in the tab only", () => {
    const session = memory();
    const local = memory();
    saveDraft({ ...EMPTY_DRAFT, text: "draft", device: "mini", folder: "~/x" }, session);
    expect(JSON.parse(session.data.get(DRAFT_KEY)!).text).toBe("draft");
    expect(local.data.size).toBe(0);
  });

  it("remembers a place trimmed, and forgets it when cleared", () => {
    const local = memory();
    rememberPlace({ device: null, folder: "  ~/code/site " }, local);
    expect(parsePlace(local.data.get(PLACE_KEY)!)).toEqual({ device: null, folder: "~/code/site" });
    rememberPlace({ device: null, folder: "  " }, local);
    expect(local.data.has(PLACE_KEY)).toBe(false);
    // A fresh tab then opens anywhere.
    expect(loadDraft(memory(), local)).toEqual(EMPTY_DRAFT);
  });

  it("lets a refusing store be", () => {
    expect(() => saveDraft(EMPTY_DRAFT, refusing)).not.toThrow();
    expect(() => rememberPlace({ device: "mini", folder: "" }, refusing)).not.toThrow();
  });
});

describe("parsePlace", () => {
  it("reads a device, a folder, or both, and nothing else", () => {
    expect(parsePlace(place("mini", ""))).toEqual({ device: "mini", folder: "" });
    expect(parsePlace(place(null, "~/a"))).toEqual({ device: null, folder: "~/a" });
    expect(parsePlace(place(null, ""))).toBeNull();
    expect(parsePlace(JSON.stringify({ device: 3, folder: ["x"] }))).toBeNull();
    expect(parsePlace("null")).toBeNull();
    expect(parsePlace(null)).toBeNull();
  });
});
