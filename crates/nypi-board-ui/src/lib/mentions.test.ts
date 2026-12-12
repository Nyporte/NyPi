import { describe, expect, it } from "vitest";
import { matchScore, mentionAt, mentionItems, rankMentions, replaceMention, type MentionSources } from "./mentions";

describe("mentionAt", () => {
  it("finds an @ at the start of the box", () => {
    expect(mentionAt("@ny", 3)).toEqual({ start: 0, end: 3, query: "ny" });
    expect(mentionAt("@", 1)).toEqual({ start: 0, end: 1, query: "" });
  });

  it("finds an @ after a space or a line break", () => {
    expect(mentionAt("look at @seed", 13)).toEqual({ start: 8, end: 13, query: "seed" });
    expect(mentionAt("first line\n@t-", 14)).toEqual({ start: 11, end: 14, query: "t-" });
    expect(mentionAt("tab\t@plan", 9)).toEqual({ start: 4, end: 9, query: "plan" });
  });

  it("ignores an @ inside a word, such as an address", () => {
    expect(mentionAt("user@example.com", 16)).toBeNull();
    expect(mentionAt("请看@计划", 5)).toBeNull();
  });

  it("is only the word the caret is in", () => {
    // The caret after a space that ended the word: no menu.
    expect(mentionAt("@nypi ", 6)).toBeNull();
    // The caret before the @: no menu.
    expect(mentionAt("hi @nypi", 3)).toBeNull();
    // The caret inside the word: the query is what is before it, the token runs to the word's end.
    expect(mentionAt("hi @nypi now", 6)).toEqual({ start: 3, end: 8, query: "ny" });
    expect(mentionAt("hi", 9)).toBeNull();
  });

  it("lets a long run of words go", () => {
    expect(mentionAt(`@${"x".repeat(65)}`, 66)).toBeNull();
    expect(mentionAt(`@${"x".repeat(64)}`, 65)?.query).toHaveLength(64);
  });
});

describe("replaceMention", () => {
  it("replaces the token and puts the caret after a space", () => {
    const text = "see @pl";
    const token = mentionAt(text, text.length)!;
    expect(replaceMention(text, token, "10-projects/site/plan.md")).toEqual({ text: "see 10-projects/site/plan.md ", caret: 29 });
  });

  it("replaces the rest of the word after the caret, and reuses a space already there", () => {
    const text = "fix @t-ab12 now";
    const token = mentionAt(text, 7)!;
    const out = replaceMention(text, token, "t-ab1234");
    expect(out.text).toBe("fix t-ab1234 now");
    expect(out.caret).toBe("fix t-ab1234 ".length);
  });

  it("keeps a line break after the token", () => {
    const text = "@go\nmore";
    const out = replaceMention(text, mentionAt(text, 3)!, "「Ship」(g1)");
    expect(out).toEqual({ text: "「Ship」(g1)\nmore", caret: "「Ship」(g1)\n".length });
  });
});

const SOURCES: MentionSources = {
  goals: [
    { id: "g-done", text: "Old launch", done: true, project: null, plan: null },
    { id: "g-site", text: "Ship the site", done: false, project: "10-projects/site", plan: "10-projects/site/plan.md", spot: { folder: "~/code/site", device: null } },
    { id: "g-seed", text: "Seed round deck", done: false, project: "10-projects/seed", plan: null, spot: { folder: "~/deck", device: "mini" } },
  ],
  spots: [{ folder: "~/code/nypi", device: null }, { folder: "~/code/site", device: null }],
  tasks: [
    { id: "t-ab12cd", goal: "Clean the build", state: "running", place: { folder: "nypi", device: null } },
    { id: "t-ff0099", goal: "Write the plan", state: "done", place: { folder: "site", device: null } },
  ],
  notes: [{ path: "10-projects/site/plan.md" }, { path: "00-inbox/seed-ideas.md" }],
};

describe("mentionItems", () => {
  it("lists open goals first, then folders, tasks, and notes, each once", () => {
    const items = mentionItems(SOURCES);
    expect(items.map((i) => i.key)).toEqual([
      "goal:g-site",
      "goal:g-seed",
      "goal:g-done",
      'folder:[null,"~/code/nypi"]',
      'folder:[null,"~/code/site"]',
      'folder:["mini","~/deck"]',
      "task:t-ab12cd",
      "task:t-ff0099",
      "note:10-projects/site/plan.md",
      "note:00-inbox/seed-ideas.md",
    ]);
  });

  it("names a goal by its words and id, and carries its place on disk", () => {
    const goal = mentionItems(SOURCES).find((i) => i.key === "goal:g-seed")!;
    expect(goal.insert).toBe("「Seed round deck」(g-seed)");
    expect(goal.spot).toEqual({ folder: "~/deck", device: "mini" });
    const folder = mentionItems(SOURCES).find((i) => i.key === 'folder:["mini","~/deck"]')!;
    expect(folder.insert).toBe("~/deck");
    expect(mentionItems(SOURCES).find((i) => i.kind === "task")!.insert).toBe("t-ab12cd");
  });
});

describe("rankMentions", () => {
  const items = mentionItems(SOURCES);

  it("shows a few of each kind for a bare @", () => {
    const kinds = rankMentions(items, "").map((i) => i.kind);
    expect(kinds).toEqual(["goal", "goal", "goal", "folder", "folder", "task", "task", "note"]);
  });

  it("ranks a task by its id prefix", () => {
    expect(rankMentions(items, "t-ab")[0].key).toBe("task:t-ab12cd");
  });

  it("finds notes by a word of their path, and goals before notes when equally good", () => {
    const keys = rankMentions(items, "plan").map((i) => i.key);
    expect(keys).toContain("note:10-projects/site/plan.md");
    // "Write the plan" (a word of the label) and the plan note (a word of the path) both match.
    expect(keys.indexOf("task:t-ff0099")).toBeLessThan(keys.indexOf("note:10-projects/site/plan.md"));
  });

  it("puts a match at the start before one inside", () => {
    const keys = rankMentions(items, "seed").map((i) => i.key);
    expect(keys[0]).toBe("goal:g-seed");
    expect(keys).toContain("note:00-inbox/seed-ideas.md");
  });

  it("matches a goal by its project and leaves out what does not match", () => {
    expect(rankMentions(items, "10-projects/site").map((i) => i.key)).toEqual(["goal:g-site", "note:10-projects/site/plan.md"]);
    expect(rankMentions(items, "zzz")).toEqual([]);
  });

  it("keeps to the limit", () => {
    expect(rankMentions(items, "", 3)).toHaveLength(3);
    expect(rankMentions(items, "e", 2)).toHaveLength(2);
  });
});

describe("matchScore", () => {
  it("orders prefix, word, inside, letters in order", () => {
    expect(matchScore("nypi board", "ny")).toBe(0);
    expect(matchScore("the nypi board", "board")).toBe(1);
    expect(matchScore("keyboard", "board")).toBe(2);
    // A later place where a word begins counts, though the first is inside a word.
    expect(matchScore("~/projects/site", "s")).toBe(1);
    expect(matchScore("~/projects/site", "si")).toBe(1);
    expect(matchScore("nypi board", "nbd")).toBe(3);
    expect(matchScore("nypi", "x")).toBeNull();
    // One letter never matches by order alone.
    expect(matchScore("nypi", "i")).toBe(2);
    expect(matchScore("abc", "c")).toBe(2);
  });

  it("ignores case", () => {
    expect(matchScore("Ship The Site", "site")).toBe(1);
  });
});
