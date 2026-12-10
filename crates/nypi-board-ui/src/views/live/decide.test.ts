import { describe, expect, it } from "vitest";
import { choiceKey, choiceSender } from "./decide";

/** A `say` whose answers the test gives. */
function scripted() {
  const calls: string[] = [];
  const answers: ((ok: boolean) => void)[] = [];
  const say = (reply: string) => {
    calls.push(reply);
    return new Promise<boolean>((resolve) => answers.push(resolve));
  };
  return { say, calls, answer: (ok: boolean) => answers.shift()!(ok) };
}

const settle = () => new Promise((r) => setTimeout(r, 0));

describe("choiceSender", () => {
  it("sends a choice once, however often it is clicked while on its way", async () => {
    const { say, calls, answer } = scripted();
    const seen: (string | null)[] = [];
    const pick = choiceSender(say, (key) => seen.push(key));
    expect(pick(choiceKey("d1", 0), "Merge it.")).toBe(true);
    expect(pick(choiceKey("d1", 0), "Merge it.")).toBe(false);
    expect(pick(choiceKey("d1", 1), "Not now.")).toBe(false);
    expect(calls).toEqual(["Merge it."]);
    answer(true);
    await settle();
    expect(seen).toEqual(["d1#0", null]);
    // Settled, another may go.
    expect(pick(choiceKey("d2", 1), "Not now.")).toBe(true);
    expect(calls).toEqual(["Merge it.", "Not now."]);
  });

  it("lets go after a refused or failed send", async () => {
    const seen: (string | null)[] = [];
    const pick = choiceSender(() => Promise.reject(new Error("offline")), (key) => seen.push(key));
    pick("d1#0", "Merge it.");
    await settle();
    expect(seen).toEqual(["d1#0", null]);
    const { say, answer } = scripted();
    const again = choiceSender(say, () => {});
    again("d1#0", "x");
    answer(false);
    await settle();
    expect(again("d1#0", "x")).toBe(true);
  });
});
