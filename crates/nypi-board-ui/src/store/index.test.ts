import { describe, expect, it } from "vitest";
import type { ChatView, Now, PlaneLive } from "@/api/types";
import { isBrief, isFresher } from "@/lib/flight";
import { useBoard } from "./index";

function flight(over: Partial<PlaneLive>): PlaneLive {
  return { plane: "chat", id: "f", step: "Writing", tail: "", at: "2026-11-30T10:00:00Z", origin: "", model: "m", startedAt: "2026-11-30T10:00:00Z", thinking: "", thinkingNow: false, text: "", tools: [], seq: 0, ...over };
}

/** A flight as `now` names it (the board's `flight_in_brief`): no words, tools, sequence, or time. */
function brief(id: string): PlaneLive {
  return flight({ id, at: "", step: "Thinking" });
}

function nowWith(chat: PlaneLive | null): Now {
  return { processes: [], planes: { chat: { live: chat }, principal: { live: null } } } as unknown as Now;
}

function chatWith(live: PlaneLive | null): ChatView {
  return { model: "m", turns: [], live } as unknown as ChatView;
}

describe("a brief flight and a whole one (decision D120)", () => {
  it("tells a brief from a flight that has only just begun", () => {
    expect(isBrief(brief("a"))).toBe(true);
    expect(isBrief(flight({ id: "a" }))).toBe(false);
    expect(isFresher(brief("a"), flight({ id: "a", seq: 3, text: "Hel" }))).toBe(false);
    expect(isFresher(flight({ id: "a" }), brief("a"))).toBe(true);
    expect(isFresher(flight({ id: "a", seq: 2 }), flight({ id: "a", seq: 3 }))).toBe(false);
  });

  it("fills in a brief from the chat view's whole flight, and no brief overwrites a flight", () => {
    const board = useBoard.getState();
    // `now` names a new flight before its own `plane` event arrives: the page holds its brief.
    board.setNow(nowWith(brief("c-1")));
    expect(useBoard.getState().chatLive?.id).toBe("c-1");
    // The chat view's whole flight of the same id fills it in.
    const whole = flight({ id: "c-1", seq: 4, text: "Hello", tail: "Hello" });
    board.setChat(chatWith(whole));
    expect(useBoard.getState().chatLive).toEqual(whole);
    // The words go on by its own events.
    board.takeDelta("chat", "c-1", 5, false, " there");
    expect(useBoard.getState().chatLive?.text).toBe("Hello there");
    // A later brief, or an older whole flight, changes nothing.
    const held = useBoard.getState().chatLive;
    board.setNow(nowWith(brief("c-1")));
    board.setChat(chatWith(flight({ id: "c-1", seq: 3, text: "Hel" })));
    expect(useBoard.getState().chatLive).toBe(held);
    // One further on is taken.
    const further = flight({ id: "c-1", seq: 9, text: "Hello there, friend" });
    board.setChat(chatWith(further));
    expect(useBoard.getState().chatLive).toEqual(further);
  });

  it("starts a flight from its brief and takes the next piece onto it", () => {
    const board = useBoard.getState();
    board.setNow(nowWith(brief("c-2")));
    board.takeDelta("chat", "c-2", 1, false, "Hi");
    expect(useBoard.getState().chatLive).toMatchObject({ id: "c-2", text: "Hi", seq: 1 });
  });
});
