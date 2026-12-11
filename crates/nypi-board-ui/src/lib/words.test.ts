// The page's words for the wire's facts (decisions D148, D158). `tsc` already fails a table or a
// switch that misses a member of its union; this runs the board's own fixture through them, so
// every fact the wire can carry reads as words and none is shown as its tag or as English.
import { describe, expect, it } from "vitest";
import { golden } from "@/api/golden";
import type { ActivityWhat, NoteWhat, Outcome, ScheduleTrigger, SpanLabel, Step, Topic } from "@/api/types";
import {
  ACTIVATION_KIND,
  ACTIVITY_KIND,
  ALERT_LEVEL,
  BUSY,
  APPLIES_FROM,
  APPROVAL_DECISION,
  BRIEFING_KIND,
  EVIDENCE_ACTION,
  GOAL_TERM,
  NEED_KIND,
  PLANE,
  PRIORITY,
  REVIEW_OUTCOME,
  REVIEW_WHY,
  RUNNER_PROBLEM,
  SCHEDULE_ACTION,
  SLOT,
  SPAN_KIND,
  SPECIALIST_KIND,
  STATUS,
  TRACE_BEGUN,
  TRACE_ORIGIN,
  TURN_TITLE,
  activityWords,
  everyWords,
  noteWords,
  outcomeWords,
  provenanceTitle,
  provenanceWords,
  spanWords,
  topicWords,
  sameAs,
  stepWords,
  triggerWords,
  waitsOn,
} from "./words";

/** Every tag of a fixture list has a word, and the word is never the tag itself. */
function worded<K extends string>(tags: readonly K[], table: Record<K, string>) {
  expect(tags.length).toBeGreaterThan(0);
  for (const tag of tags) {
    expect(table[tag], tag).toMatch(/\S/);
    expect(table[tag], tag).not.toBe(tag);
  }
}

describe("the words for the wire's tags", () => {
  it("has one for every tag the fixture holds", () => {
    worded(golden.Plane, PLANE);
    worded(golden.TaskStanding, STATUS);
    worded(golden.RunEnd, STATUS);
    worded(golden.TraceStatus, STATUS);
    worded(golden.ActivationState, STATUS);
    worded(golden.OutboxStatus, STATUS);
    worded(golden.ActivationPriority, PRIORITY);
    worded(golden.ActivationKind, ACTIVATION_KIND);
    worded(golden.TurnOrigin, TURN_TITLE);
    worded(golden.TraceOrigin, TRACE_ORIGIN);
    worded(golden.TraceOrigin, TRACE_BEGUN);
    worded(golden.SpanKind, SPAN_KIND);
    worded(golden.ApprovalDecision, APPROVAL_DECISION);
    worded(golden.BriefingKind, BRIEFING_KIND);
    worded(golden.ActivityKind, ACTIVITY_KIND);
    worded(golden.GoalTerm, GOAL_TERM);
    worded(golden.SpecialistKind, SPECIALIST_KIND);
    worded(golden.ScheduleAction, SCHEDULE_ACTION);
    worded(golden.AppliesFrom, APPLIES_FROM);
    worded(golden.ReviewWhy, REVIEW_WHY);
    worded(golden.ReviewOutcome, REVIEW_OUTCOME);
    worded(golden.AlertLevel, ALERT_LEVEL);
    worded(golden.Busy, BUSY);
    worded(golden.EvidenceAction, EVIDENCE_ACTION);
    for (const slot of golden.ModelSlot) {
      expect(SLOT[slot].title, slot).toMatch(/\S/);
      expect(SLOT[slot].about, slot).toMatch(/。$/);
    }
    for (const problem of golden.RunnerProblem) expect(RUNNER_PROBLEM[problem]("agy")).toContain("agy");
    for (const item of golden.InboxItem) if (item.kind !== "decision") expect(NEED_KIND[item.kind]).toMatch(/\S/);
  });

  it("says what a waiting task counts on, from the schedule ids the wire carries", () => {
    // The wire sent "schedule s-1" and "all of 3" as English (decision D150 sends the ids).
    const waiting = golden.Now.flatMap((now) => now.graph).filter((task) => task.waits?.length);
    expect(waiting.length).toBeGreaterThan(0);
    for (const task of waiting) expect(waitsOn(task.waits ?? [])).toBe(`等待定时任务 ${(task.waits ?? []).join("、")}`);
    expect(waitsOn(["s-1"])).toBe("等待定时任务 s-1");
    expect(waitsOn(["s-1", "s-2"])).toBe("等待定时任务 s-1、s-2");
    expect(waitsOn(["s-1", "s-2"])).not.toMatch(/schedule|all of/i);
  });

  it("says the states that were shown raw", () => {
    expect(STATUS.interrupted).toBe("已中断");
    expect(STATUS.planned).toBe("待开始");
    expect(ACTIVATION_KIND.taskSettledBatch).toBe("多个任务已结束");
    // A stored tag this version does not know reads as the catch-all, which has words too.
    expect([STATUS.other, ACTIVATION_KIND.other, PRIORITY.other]).toEqual(["未知", "其他触发", "—"]);
  });

  it("keeps the planes' own names, and one name for each thing", () => {
    expect([PLANE.chat, PLANE.principal, PLANE.worker]).toEqual(["Chat", "Principal", "Worker"]);
    expect([SLOT.chat.title, SLOT.principal.title, SLOT.work.title]).toEqual(["Chat", "Principal", "Worker"]);
    expect(sameAs("work")).toBe("与 Worker 相同");
    expect(sameAs("chat")).toBe("与 Chat 相同");
    // The Global Duty Review, an approval, and an alert are said the same wherever they show.
    expect(ACTIVATION_KIND.idle).toBe("全局履职复盘");
    expect(TRACE_ORIGIN.dmn).toBe(ACTIVATION_KIND.idle);
    expect(NEED_KIND.approval).toBe(ACTIVITY_KIND.approval);
    expect(SPAN_KIND.approval).toBe(ACTIVITY_KIND.approval);
    expect(NEED_KIND.alert).toBe(ACTIVITY_KIND.alert);
  });

  it("names what a review's Briefing Pack holds, and the Vault's inbox as the Vault does", () => {
    // Decision D149: a Global Duty Review opens with these, each said once.
    expect([BRIEFING_KIND.tasks, BRIEFING_KIND.memory, BRIEFING_KIND.inbox, BRIEFING_KIND.upkeep, BRIEFING_KIND.reviews]).toEqual(["近期任务", "Memory", "收件箱", "Vault 整理", "近期复盘"]);
    // The inbox of a pack is the Vault's folder, never what waits on the user.
    expect(BRIEFING_KIND.inbox).not.toContain("待你");
    expect(new Set(golden.BriefingKind.map((kind) => BRIEFING_KIND[kind])).size).toBe(golden.BriefingKind.length);
  });

  it("has no card for a review by hand: a review runs on the Principal alone", () => {
    expect(golden.ModelSlot).toEqual(["chat", "lookup", "principal", "work", "reflection", "portrait", "observer", "guardian"]);
    expect(Object.keys(SLOT).sort()).toEqual([...golden.ModelSlot].sort());
    for (const slot of golden.ModelSlot) expect(`${SLOT[slot].title}${SLOT[slot].about}`).not.toContain("手动复盘");
  });

  it("says what began a trace as a phrase", () => {
    expect(golden.TraceOrigin.map((origin) => TRACE_BEGUN[origin])).toEqual(["由你发起", "由定时任务发起", "由 Webhook 发起", "由全局履职复盘发起", "直接启动"]);
  });

  it("says from when a model applies, differently for each", () => {
    expect(APPLIES_FROM.turn).toBe("下一轮对话起生效");
    expect(APPLIES_FROM.takeover).toBe("内置循环下次接手时生效");
    expect(new Set(golden.AppliesFrom.map((from) => APPLIES_FROM[from])).size).toBe(golden.AppliesFrom.length);
  });
});

describe("a step in words", () => {
  it("reads the same for a process and a flight, since it is one fact", () => {
    const steps: Step[] = golden.Step;
    const said = steps.map(stepWords);
    expect(said).toEqual(["空闲", "等待模型", "思考中", "撰写中", "调用 bash", "重试 1/3", "压缩 Context", "等你允许 bash"]);
    // Every flight the fixture's stream carries has a step the same words say.
    const flights = golden.LiveEvent.flatMap((event) => (event.event === "plane" ? [event.live] : []));
    expect(flights.length).toBeGreaterThan(0);
    for (const live of flights) expect(stepWords(live.step)).toMatch(/\S/);
  });
});

describe("a schedule's trigger in words", () => {
  const at = Date.parse("2026-11-30T12:00:00Z");
  const say = (trigger: ScheduleTrigger) => triggerWords(trigger, at);

  it("says every trigger of the fixture, and no part of it as English", () => {
    const triggers: ScheduleTrigger[] = golden.ScheduleTrigger;
    expect(new Set(triggers.map((trigger) => trigger.kind))).toEqual(new Set(["at", "every", "daily", "fileChanged", "command"]));
    for (const trigger of triggers) {
      const words = say(trigger);
      expect(words.title).toMatch(/\S/);
      expect(`${words.title}${words.note ?? ""}`).not.toMatch(/when|every|daily|succeeds|changes|checked|min\b/i);
    }
  });

  it("reads intervals as they are said", () => {
    expect([1, 5, 60, 90, 120, 1440, 4320].map(everyWords)).toEqual(["每 1 分钟", "每 5 分钟", "每小时", "每 90 分钟", "每 2 小时", "每天", "每 3 天"]);
    expect(say({ kind: "every", minutes: 30 })).toEqual({ title: "每 30 分钟" });
  });

  it("names the days a daily one fires on, in the week's order", () => {
    expect(say({ kind: "daily", time: "09:00", weekdays: [] }).title).toBe("每天 09:00");
    expect(say({ kind: "daily", time: "09:00", weekdays: ["sun", "mon", "tue", "wed", "thu", "fri", "sat"] }).title).toBe("每天 09:00");
    expect(say({ kind: "daily", time: "08:30", weekdays: ["fri", "mon", "wed", "tue", "thu"] }).title).toBe("工作日 08:30");
    expect(say({ kind: "daily", time: "10:00", weekdays: ["sun", "sat"] }).title).toBe("周末 10:00");
    expect(say({ kind: "daily", time: "18:00", weekdays: ["fri", "mon"] }).title).toBe("每周一、周五 18:00");
  });

  it("shows a condition's command whole, as it was written", () => {
    // The stray backtick: a command with backticks of its own was cut at the wrong one.
    const command = "test -f `date +%F`.done";
    expect(say({ kind: "command", command, everyMinutes: 5, when: "succeeds" })).toEqual({ title: "检查通过时", code: command, note: "每 5 分钟检查" });
    expect(say({ kind: "command", command: "git status --short", everyMinutes: 60, when: "changes" })).toEqual({ title: "输出变化时", code: "git status --short", note: "每小时检查" });
    expect(say({ kind: "fileChanged", path: "/work/shop/orders.csv" })).toEqual({ title: "文件变化时", code: "/work/shop/orders.csv" });
  });

  it("says a time named once as a date, and one that does not read as it was written", () => {
    // Where the reader is, whatever the zone the test runs in.
    expect(say({ kind: "at", at: new Date(2026, 11, 1, 9, 0).toISOString() }).title).toBe("12月1日 周二 09:00");
    expect(say({ kind: "at", at: "next tuesday" }).title).toBe("next tuesday");
  });
});

/** Each example of a fixture list says something, in the page's language: not its tag, and none of
 * the English sentences the board used to send (decision D158). Names, ids, and what somebody wrote
 * come as they are, so the test takes those out of the words before it looks. */
function said<T extends { kind: string } | { code: string }>(list: readonly T[], words: (value: T) => string, kept: (value: T) => string[] = () => []) {
  expect(list.length).toBeGreaterThan(0);
  const all = new Set<string>();
  for (const value of list) {
    const tag = "kind" in value ? value.kind : value.code;
    const text = words(value);
    all.add(text);
    expect(text, tag).toMatch(/\S/);
    expect(text, tag).not.toBe(tag);
    let rest = text;
    for (const free of kept(value)) rest = rest.replace(free, "");
    expect(rest, tag).not.toMatch(/\b(the|is|was|not|and|try|again|sent|saved|could|from|run(s|ning)?)\b/i);
  }
  // No two different facts read alike.
  expect(all.size, "distinct words").toBe(new Set(list.map((value) => JSON.stringify(value))).size);
}

describe("what a span, an activation, and an event are, in words", () => {
  const topicKept = (topic: Topic): string[] => {
    switch (topic.kind) {
      case "said":
        return [topic.text];
      case "review":
        return [topic.name, topic.task];
      case "reviewBatch":
        return [...topic.tasks, topic.goal ?? ""];
      case "material":
        return [topic.note];
      case "schedule":
        return [topic.text];
      case "globalReview":
        return [];
    }
  };

  it("says every topic the fixture holds", () => {
    const topics: Topic[] = golden.Topic;
    said(topics, topicWords, topicKept);
    expect(topics.map(topicWords)).toEqual([
      "clean the build",
      "再次审核任务 t1：Clean the build",
      "审核目标 g-1 的 2 个任务：t1、t2",
      "归档外部材料：inbox/2026-11-30-build-log.md",
      "定时任务：Check the backups",
      "全局履职复盘（没有任务运行时）",
    ]);
  });

  it("says every span label the fixture holds", () => {
    const labels: SpanLabel[] = golden.SpanLabel;
    said(labels, spanWords, (label) => {
      switch (label.kind) {
        case "said":
          return [label.text];
        case "activation":
          return topicKept(label.topic);
        case "tool":
          return [label.name, label.summary];
        case "delivery":
          return [label.headline];
        default:
          return [];
      }
    });
    expect(labels.map(spanWords)).toEqual([
      "clean the build",
      "Chat 查询",
      "P1 审核任务 t1：Clean the build",
      "Briefing Pack · 4 项",
      "第 2 次模型调用 → start_task",
      "bash：cargo build",
      "审核：退回 t1",
      "与其他任务一起审核（a-9）",
      "核验记录：有改动未经检查",
      "重试 2/3 · 4 秒后",
      "重试 3 次后放弃",
      "压缩 Context · 约 120k token",
      "审批：bash",
      "直接交付：The build is clean",
    ]);
  });

  it("says a turn under way and a model at work", () => {
    expect(spanWords({ kind: "turn", origin: "userSay", live: true })).toBe("对话轮次（进行中）");
    expect(spanWords({ kind: "model", call: null, tools: [], now: "thinking" })).toBe("模型调用 · 思考中");
    expect(spanWords({ kind: "review", sentBack: [] })).toBe("审核：通过");
  });

  it("says every event row and every note the fixture holds", () => {
    const rows: ActivityWhat[] = golden.ActivityWhat;
    said(rows, activityWords, (what) => (what.kind === "task" ? [what.goal] : []));
    const notes: NoteWhat[] = golden.NoteWhat;
    said(notes, noteWords);
    expect(noteWords({ kind: "retry", attempt: 2, maxAttempts: 3, delayMs: 1500 })).toBe("重试 2/3 · 1.5 秒后");
    expect(noteWords({ kind: "retry", attempt: 1, maxAttempts: 3, delayMs: 120_000 })).toBe("重试 1/3 · 2 分钟后");
  });

  it("says who wrote a memory, and keeps the session for the tooltip", () => {
    const source = { by: "lucia", task: "t-1", session: "0f3c9a2e-77" };
    expect(provenanceWords(source)).toBe("来自 lucia · 任务 t-1");
    expect(provenanceTitle(source)).toBe("来自 lucia · 任务 t-1 · 会话 0f3c9a2e-77");
    expect(provenanceWords({ by: "", task: null, session: null })).toBe("");
  });
});

describe("what came of an action, in words", () => {
  it("says every outcome the fixture holds", () => {
    const outcomes: Outcome[] = golden.Outcome;
    said(outcomes, outcomeWords, (outcome) => {
      switch (outcome.code) {
        case "admitted":
        case "turnedAway":
          return [outcome.name];
        case "modelSaved":
          return [outcome.model ?? ""];
        case "runnerSaved":
          return [outcome.agent ?? ""];
        case "unknownModel":
          return [outcome.model];
        case "unknownThinking":
          return [outcome.level];
        case "unknownRunner":
          return [outcome.runner];
        case "runnerUnavailable":
          return [outcome.agent, "tasks.acpAgents"];
        case "reviewSaved":
          return ["nypi review run"];
        case "hubNotRunning":
          return ["nypi hub up"];
        default:
          return [];
      }
    });
  });

  it("says the outcomes a person meets most as the app does", () => {
    // NyPi.app's `Words.answer` says these the same (apps/macos/Words.swift).
    expect(outcomeWords({ code: "approved" })).toBe("已允许");
    expect(outcomeWords({ code: "denied" })).toBe("已拒绝");
    expect(outcomeWords({ code: "gone" })).toBe("已不在等待：进程已继续或已结束");
    expect(outcomeWords({ code: "admitted", name: "laptop", execOnly: true })).toBe("已接纳 laptop（仅执行任务）");
    expect(outcomeWords({ code: "tooLarge", limit: 20 * 1024 * 1024 })).toBe("文件超过 20 MB");
    expect(outcomeWords({ code: "modelSaved", slot: "work", model: null })).toBe("Worker 改用默认模型");
  });
});
