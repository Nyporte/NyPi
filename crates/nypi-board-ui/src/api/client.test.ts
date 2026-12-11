// Uploading a file for a message (decision D141): the bytes as the body with the CSRF value, a
// stale value learnt again once, and the board's refusals in the page's words.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useBoard } from "@/store";
import { uploadAttachment, uploadRefusal } from "./client";

interface Call {
  url: string;
  init?: RequestInit;
}

let calls: Call[] = [];

/** A fetch answering in turn: `/api/hello` always with a new CSRF value, each upload with the next of `answers`. */
function board(answers: (() => Response)[]) {
  let hellos = 0;
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    calls.push({ url, init });
    if (url === "/api/hello") return new Response(JSON.stringify({ csrf: `c${++hellos}` }), { status: 200 });
    const next = answers.shift();
    if (!next) throw new Error("no answer left");
    return next();
  });
}

const json = (status: number, body: unknown) => () => new Response(JSON.stringify(body), { status });
const stored = { path: "attachments/shot.png", name: "shot.png", mimeType: "image/png", bytes: 3 };
const uploads = () => calls.filter((c) => c.url.startsWith("/api/attachments"));

beforeEach(() => {
  calls = [];
  vi.stubGlobal("window", globalThis);
  useBoard.getState().setCsrf("c0");
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("uploadAttachment", () => {
  it("sends the bytes with the name and the CSRF value, and answers the board's record", async () => {
    board([json(200, stored)]);
    const file = new Blob([new Uint8Array([1, 2, 3])], { type: "image/png" });
    const result = await uploadAttachment(file, "截图 1.png");
    expect(result).toEqual({ ok: true, attachment: stored });
    const [call] = uploads();
    expect(call.url).toBe("/api/attachments?name=%E6%88%AA%E5%9B%BE%201.png");
    expect(call.init?.method).toBe("POST");
    expect(call.init?.credentials).toBe("same-origin");
    expect((call.init?.headers as Record<string, string>)["x-board-csrf"]).toBe("c0");
    expect(call.init?.body).toBe(file);
  });

  it("learns the CSRF value first when the page has none", async () => {
    useBoard.getState().setCsrf("");
    board([json(200, stored)]);
    await uploadAttachment(new Blob(["x"]), "a.txt");
    expect(calls.map((c) => c.url)).toEqual(["/api/hello", "/api/attachments?name=a.txt"]);
    expect((uploads()[0].init?.headers as Record<string, string>)["x-board-csrf"]).toBe("c1");
  });

  it("sends again, once, with a new CSRF value after a 403", async () => {
    board([json(403, { ok: false, outcome: { code: "staleCsrf" }, detail: "" }), json(200, stored)]);
    const result = await uploadAttachment(new Blob(["x"]), "shot.png");
    expect(result.ok).toBe(true);
    expect(calls.map((c) => c.url)).toEqual(["/api/attachments?name=shot.png", "/api/hello", "/api/attachments?name=shot.png"]);
    expect((uploads()[1].init?.headers as Record<string, string>)["x-board-csrf"]).toBe("c1");
  });

  it("gives up after a second 403", async () => {
    board([json(403, { ok: false, outcome: { code: "staleCsrf" }, detail: "" }), json(403, { ok: false, outcome: { code: "staleCsrf" }, detail: "" })]);
    const result = await uploadAttachment(new Blob(["x"]), "shot.png");
    expect(result).toEqual({ ok: false, aborted: false, message: "请重新载入看板后再试" });
    expect(uploads()).toHaveLength(2);
  });

  it("says what came of a refused file in the page's words, NyPi's own beside them, and does not send it again", async () => {
    board([json(413, { ok: false, outcome: { code: "tooLarge", limit: 20 * 1024 * 1024 }, detail: "" })]);
    expect(await uploadAttachment(new Blob(["x"]), "big.mov")).toEqual({ ok: false, aborted: false, message: "文件超过 20 MB" });
    board([json(400, { ok: false, outcome: { code: "emptyFile" }, detail: "" })]);
    expect(await uploadAttachment(new Blob(["x"]), "empty.txt")).toEqual({ ok: false, aborted: false, message: "文件为空" });
    board([json(400, { ok: false, outcome: { code: "fileRefused" }, detail: "an attachment needs a file name" })]);
    expect(await uploadAttachment(new Blob(["x"]), ".")).toEqual({ ok: false, aborted: false, message: "Vault 不接受这个文件", detail: "an attachment needs a file name" });
    expect(uploads()).toHaveLength(3);
  });

  it("refuses an answer that is not a record", async () => {
    board([json(200, { ok: true })]);
    expect(await uploadAttachment(new Blob(["x"]), "a.txt")).toMatchObject({ ok: false, aborted: false });
  });

  it("says when the board did not answer, and is quiet when the page stopped it", async () => {
    vi.stubGlobal("fetch", async () => {
      throw new TypeError("Failed to fetch");
    });
    expect(await uploadAttachment(new Blob(["x"]), "a.txt")).toEqual({ ok: false, aborted: false, message: "上传失败：Failed to fetch" });
    const stop = new AbortController();
    vi.stubGlobal("fetch", (_url: string, init?: RequestInit) => {
      return new Promise((_, reject) => init?.signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError"))));
    });
    const running = uploadAttachment(new Blob(["x"]), "a.txt", stop.signal);
    stop.abort();
    expect(await running).toMatchObject({ ok: false, aborted: true });
  });

  it("names every status it may meet", () => {
    expect(uploadRefusal(401)).toBe("看板已锁定，请重新登录后再附加");
    expect(uploadRefusal(500, { code: "notKept" })).toBe("看板未能保存该文件");
    expect(uploadRefusal(400, { code: "emptyFile" })).toBe("文件为空");
    expect(uploadRefusal(413, { code: "tooLarge", limit: 20 * 1024 * 1024 })).toBe("文件超过 20 MB");
    expect(uploadRefusal(502)).toBe("上传失败：HTTP 502");
  });
});
