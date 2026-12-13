// Where a cited `[tN]` is looked for (P1-26): the tasks the reply's stimulus names come first and
// need no read of its activation, which may be gone from the logs; the activation is asked only
// when the stimulus names none; the reply's own lookups are the last resort.
import { describe, expect, it } from "vitest";
import type { ChatTurn } from "@/api/types";
import { citeSources, citeTaskIds } from "./CitePreview";

const stimulus = (taskIds: string[]): ChatTurn["stimulus"] => ({ activation: "a-gone", kind: "update", headline: "", mustConvey: [], askUser: null, taskIds });
const call = (args: string): ChatTurn["toolCalls"][number] => ({ name: "task_show", arguments: args }) as ChatTurn["toolCalls"][number];

describe("the tasks a reply's citations point into", () => {
  it("takes the stimulus's tasks without asking for the activation", async () => {
    const asked: string[] = [];
    const ids = await citeTaskIds(citeSources({ stimulus: stimulus(["t-aaaaaa1", "t-bbbbbb2", "t-aaaaaa1"]), toolCalls: [] }), async (id) => {
      asked.push(id);
      throw new Error("404 Not Found");
    });
    expect(ids).toEqual(["t-aaaaaa1", "t-bbbbbb2"]);
    expect(asked).toEqual([]);
  });

  it("asks the activation only when the stimulus names none, and falls back to the lookups when it is gone", async () => {
    const turn = { stimulus: stimulus([]), toolCalls: [call('{"id":"t-cccccc3"}')] };
    expect(await citeTaskIds(citeSources(turn), async () => ["t-dddddd4", "t-dddddd4"])).toEqual(["t-dddddd4"]);
    // A pruned activation answers 404: the reply's own lookups still name a task.
    expect(await citeTaskIds(citeSources(turn), () => Promise.reject(new Error("404")))).toEqual(["t-cccccc3"]);
    expect(await citeTaskIds(citeSources(turn), async () => [])).toEqual(["t-cccccc3"]);
  });

  it("reads nothing for a direct reply with no stimulus", async () => {
    let asked = false;
    const ids = await citeTaskIds(citeSources({ stimulus: null, toolCalls: [call("t-eeeeee5")] }), async () => {
      asked = true;
      return [];
    });
    expect(ids).toEqual(["t-eeeeee5"]);
    expect(asked).toBe(false);
  });
});
