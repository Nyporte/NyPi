// The page's words for what the board sends as facts (decisions D148, D158). The wire carries a
// plane, a standing, a step, a trigger in its parts, a model slot, what a span or an activation is,
// what happened, and what came of an action; this one module says each of them in the page's
// language. Every table and switch is keyed by the wire's own union, so a fact that gains a member
// and has no word here fails `npm run typecheck`: nothing is shown "as it came", and no view keeps
// a table of its own. Names, ids, and what somebody wrote are put in as they came; what NyPi said
// in its own words (an outcome's `detail`) is never joined into a sentence here.
import type {
  ActivationKind,
  ActivationPriority,
  ActivationState,
  ActivityKind,
  ActivityWhat,
  AlertLevel,
  AppliesFrom,
  ApprovalDecision,
  BriefingKind,
  Busy,
  CommandWhen,
  EvidenceAction,
  GoalTerm,
  HarnessReadiness,
  HarnessUnavailable,
  InboxItem,
  ModelService,
  ModelSlot,
  NoteWhat,
  Outcome,
  OutboxStatus,
  Plane,
  Provenance,
  ReviewOutcome,
  ReviewWhy,
  RunEnd,
  RunnerProblem,
  ScheduleAction,
  ScheduleTrigger,
  SpanKind,
  SpanLabel,
  SpecialistKind,
  Step,
  TaskStanding,
  Topic,
  TraceOrigin,
  TraceStatus,
  TurnOrigin,
  Weekday,
} from "@/api/types";
import { stamp, tokens } from "./format";
import { formatBytes } from "./userAttachments";

/** One name for each thing, wherever the page says it. */
export const MACHINE_KIND: Record<import("@/api/types").MachineKind, string> = {
  computer: "电脑", android: "Android", iphone: "iPhone",
};
export const DEVICE_ADMISSION: Record<import("@/api/types").DeviceAdmission, string> = {
  personal: "个人设备", "exec-only": "仅执行任务", browser: "已授权浏览器",
};
export const DEVICE_ROLE: Record<import("@/api/types").DeviceRole, string> = {
  hub: "Hub · 本机节点", node: "节点", interface: "浏览器界面",
};
export const FLEET_APPROVAL: Record<import("@/api/types").FleetApproval, string> = {
  off: "关闭", risky: "有风险时询问", all: "除只读操作外均询问",
};
export const REVIEW = "全局履职复盘";

/** Render the hub's order verbatim, identifying the executor that calls a model API directly. */
export function runnerOrderText(order: string[]): string {
  return order.map(name => name === "native" ? "NyPi 内置循环（直连 API）" : name).join(" → ");
}
export const APPROVAL = "审批";
export const ALERT = "警报";
const SCHEDULE = "定时任务";

/** The planes keep the system's own names, the same in the code, the docs, and the page. */
export const PLANE: Record<Plane, string> = { chat: "Chat", principal: "Principal", worker: "Worker", harness: "Harness" };

/** Everything a status tag may say: how a task stands, how a run ended, how a trace or a span
 * went, where an activation is, how far a notice got. One word for a tag they share. */
export type Status = TaskStanding | RunEnd | TraceStatus | ActivationState | OutboxStatus;

export const STATUS: Record<Status, string> = {
  planned: "待开始",
  running: "运行中",
  waiting: "等待中",
  blocked: "受阻",
  done: "已完成",
  failed: "失败",
  cancelled: "已取消",
  stalled: "停滞",
  interrupted: "已中断",
  continuing: "继续中",
  ok: "正常",
  error: "错误",
  queued: "排队中",
  active: "进行中",
  suspended: "已挂起",
  joined: "已并入",
  finished: "已结束",
  stopped: "已停止",
  pending: "待发送",
  sent: "已发送",
  seen: "已读",
  other: "未知",
};

/** A step in a few words: 思考中, 撰写中, 调用 bash, 重试 2/3, 等你允许 bash. A process's step and a
 * flight's are the same fact, so they read the same. */
export function stepWords(step: Step): string {
  switch (step.kind) {
    case "idle":
      return "空闲";
    case "waiting":
      return "等待模型";
    case "thinking":
      return "思考中";
    case "writing":
      return "撰写中";
    case "tool":
      return `调用 ${step.name}`;
    case "retrying":
      return `重试 ${step.attempt}/${step.maxAttempts}`;
    case "compacting":
      return "压缩 Context";
    case "approval":
      return `等你允许 ${step.tool}`;
  }
}

/** An activation's priority as its tag says it. */
export const PRIORITY: Record<ActivationPriority, string> = { "P0 User": "P0", "P1 Event": "P1", "P2 Idle": "P2", other: "—" };

/** What woke the Principal. */
export const ACTIVATION_KIND: Record<ActivationKind, string> = {
  userSignal: "来自 Chat 的信号",
  taskSettled: "任务已结束",
  taskSettledBatch: "多个任务已结束",
  inbound: "收到外部材料",
  schedulePrompt: `${SCHEDULE}触发`,
  idle: REVIEW,
  other: "其他触发",
};

/** What a chat turn is, as the heading of its detail. */
export const TURN_TITLE: Record<TurnOrigin, string> = {
  userSay: "Lucia 如何回答",
  chatLookup: "Lucia 查询了什么",
  principalStimulus: "来自 Principal 的更新",
  other: "Lucia 如何回答",
};

/** Why a Global Duty Review ran. The last four are the reasons of the engines it replaced
 * (decision D145), which the pass log still holds. */
export const REVIEW_WHY: Record<ReviewWhy, string> = {
  quiet: "没有任务运行时",
  periodic: "任务运行期间的定时复盘",
  manual: "手动发起",
  idle: "空闲巡视（旧）",
  interval: "定时巡视（旧）",
  goalReview: "目标巡检（旧）",
  autopilot: "Autopilot（旧）",
};

/** What came of a review. */
export const REVIEW_OUTCOME: Record<ReviewOutcome, string> = { nothing: "无需处理", note: "已处理", failed: "未能完成" };

/** What began a trace: in a word for a row of the list, and as a phrase for the trace's head. */
export const TRACE_ORIGIN: Record<TraceOrigin, string> = { user: "你", schedule: SCHEDULE, webhook: "Webhook", dmn: REVIEW, direct: "直接启动" };
export const TRACE_BEGUN: Record<TraceOrigin, string> = {
  user: "由你发起",
  schedule: `由${SCHEDULE}发起`,
  webhook: "由 Webhook 发起",
  dmn: `由${REVIEW}发起`,
  direct: TRACE_ORIGIN.direct,
};

/** The evidence the harness draws from a task's session, and the worker's own report beside it
 * (decision D159): the page says what each is for, never the file or the program behind it. */
export const EVIDENCE = "核验记录";
export const EVIDENCE_SOURCE = "系统独立采集";
export const REPORT = "执行报告";
export const REPORT_SOURCE = "由任务撰写";

/** What a cited step did. */
export const EVIDENCE_ACTION: Record<EvidenceAction, string> = {
  command: "命令",
  write: "写入",
  edit: "编辑",
  delete: "删除",
  move: "移动",
  read: "读取",
  search: "搜索",
  request: "请求",
  other: "其他",
};

/** What one span of a trace is. */
export const SPAN_KIND: Record<SpanKind, string> = {
  turn: "对话轮次",
  activation: "激活",
  briefing: "Briefing Pack",
  task: "任务",
  tool: "工具调用",
  review: "审核",
  delivery: "直接交付",
  evidence: EVIDENCE,
  retry: "重试",
  compaction: "压缩 Context",
  approval: APPROVAL,
  model: "模型调用",
};

/** What came of an approval question. */
export const APPROVAL_DECISION: Record<ApprovalDecision, string> = { approved: "已允许", denied: "已拒绝", waiting: "等待答复" };

/** What an item of a Briefing Pack is. `inbox` is the Vault's own folder (收件箱 in the Vault's
 * tree), never what waits on the user; `digest` is in packs made before decision D149. */
export const BRIEFING_KIND: Record<BriefingKind, string> = {
  plan: "计划",
  entity: "笔记",
  playbook: "做法",
  memory: "Memory",
  asset: "资产",
  findings: "发现",
  conversation: "对话",
  material: "材料",
  tasks: "近期任务",
  inbox: "收件箱",
  upkeep: "Vault 整理",
  reviews: "近期复盘",
  digest: "目标现状",
  other: "其他",
};

/** What a row of the raw events is; the order is the filter's. */
export const ACTIVITY_KIND: Record<ActivityKind, string> = {
  task: "任务",
  alert: ALERT,
  approval: APPROVAL,
  trigger: SCHEDULE,
  reflection: "反思",
  board: "你的操作",
};

/** What something that waits on the user is, as its entity in the conversation names it. A
 * decision is its own reply's bubble and is named there. */
export const NEED_KIND: Record<Exclude<InboxItem["kind"], "decision">, string> = {
  approval: APPROVAL,
  join: "设备加入",
  alert: ALERT,
};

/** How far ahead a goal looks. */
export const GOAL_TERM: Record<GoalTerm, string> = { short: "本周", medium: "本季度", long: "长期" };

/** How a specialist runs. */
export const SPECIALIST_KIND: Record<SpecialistKind, string> = { native: "内置", external: "外部程序（已停用）" };

// Schedules.

const WEEKDAY: Record<Weekday, string> = { mon: "周一", tue: "周二", wed: "周三", thu: "周四", fri: "周五", sat: "周六", sun: "周日" };
const WEEK: Weekday[] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

const COMMAND_WHEN: Record<CommandWhen, string> = { succeeds: "检查通过时", changes: "输出变化时" };

/** What a waiting task counts on to bring Lucia back: the schedules it named, by id. */
export function waitsOn(schedules: readonly string[]): string {
  return `等待${SCHEDULE} ${schedules.join("、")}`;
}

/** What a schedule does when it fires: tells the user, or asks Lucia. */
export const SCHEDULE_ACTION: Record<ScheduleAction, string> = { notify: "提醒你", prompt: "交给 Lucia" };

/** Minutes as an interval reads: 每 5 分钟, 每小时, 每 2 小时, 每天, 每 3 天. */
export function everyWords(minutes: number): string {
  const count = (n: number, unit: string, one: string) => (n === 1 ? one : `每 ${n} ${unit}`);
  if (minutes > 0 && minutes % 1440 === 0) return count(minutes / 1440, "天", "每天");
  if (minutes > 0 && minutes % 60 === 0) return count(minutes / 60, "小时", "每小时");
  return `每 ${minutes} 分钟`;
}

/** The days a daily schedule fires on: none named is every day, as the scheduler reads it. */
function daysWords(days: readonly Weekday[]): string {
  const on = WEEK.filter((day) => days.includes(day));
  const are = (...want: Weekday[]) => on.length === want.length && want.every((day) => on.includes(day));
  if (on.length === 0 || on.length === WEEK.length) return "每天";
  if (are("mon", "tue", "wed", "thu", "fri")) return "工作日";
  if (are("sat", "sun")) return "周末";
  return `每${on.map((day) => WEEKDAY[day]).join("、")}`;
}

/** What sets a schedule off, from its parts: the words of its row, the command or the path a
 * condition watches (drawn as code beneath them), and how often a condition is checked. */
export interface TriggerWords {
  title: string;
  code?: string;
  note?: string;
}

export function triggerWords(trigger: ScheduleTrigger, now: number = Date.now()): TriggerWords {
  switch (trigger.kind) {
    case "at": {
      const said = stamp(trigger.at, now);
      // A time the board could not read comes as it was written.
      return { title: said === "—" ? trigger.at : said };
    }
    case "every":
      return { title: everyWords(trigger.minutes) };
    case "daily":
      return { title: `${daysWords(trigger.weekdays)} ${trigger.time}` };
    case "fileChanged":
      return { title: "文件变化时", code: trigger.path };
    case "command":
      return { title: COMMAND_WHEN[trigger.when], code: trigger.command, note: `${everyWords(trigger.everyMinutes)}检查` };
  }
}

// Settings.

/** A part of Lucia that runs on a model, as its card on the Settings page says it: the planes by
 * their own names, the rest by what they do. */
export const SLOT: Record<ModelSlot, { title: string; about: string }> = {
  chat: { title: "Chat", about: "Lucia 与你对话时用的模型。选一个快的，回复才及时。" },
  lookup: { title: "Chat 查询", about: "首次回复后的只读快速查询：任务、NyPi 自身的状态、笔记、文件和网页。" },
  principal: { title: "Principal", about: "决定做什么、启动工作并审核结果：用你最强的模型。" },
  work: { title: "Worker", about: "执行任务：读写文件、运行命令。" },
  reflection: { title: "反思", about: "任务结束后回顾它，写下值得记住的经验。" },
  portrait: { title: "Portrait", about: "维护一份关于你偏好的简短画像。" },
  observer: { title: "任务观察", about: "从旁观察长时间运行的任务，出问题时引导它。" },
  guardian: { title: `${APPROVAL}审核员`, about: `先审核 Worker 和编码 Agent 的${APPROVAL}请求：明显安全的直接放行，有风险或不明确的交给你。` },
};

/** Auxiliary purposes in the economics report use the same names as their model settings. */
export const MODEL_SERVICE: Record<ModelService, string> = {
  reflection: SLOT.reflection.title,
  portrait: SLOT.portrait.title,
  observer: SLOT.observer.title,
  guardian: SLOT.guardian.title,
  compaction: "上下文压缩",
};

/** The thinking levels NyPi knows (`ThinkingLevel` in nypi-ai's models.rs), lowest first. The wire
 * and the actions carry each as its identifier (`settings.json` and the command line take the
 * same); only what the page shows is worded. */
export type ThinkingLevel = "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max";

export const THINKING_LEVEL: Record<ThinkingLevel, string> = {
  off: "关闭",
  minimal: "极低",
  low: "低",
  medium: "中",
  high: "高",
  xhigh: "超高",
  max: "最高",
};

/** A thinking level in the page's words; a level a harness offers that NyPi has no word for (its own
 * identifier, advertised on this visit) is shown as the harness names it. */
export function thinkingLabel(level: string): string {
  return Object.hasOwn(THINKING_LEVEL, level) ? THINKING_LEVEL[level as ThinkingLevel] : level;
}

/** A level with its identifier beside it when its word is not the identifier, where the identifier
 * itself is what the user sees elsewhere (a model id that carries it). */
export function thinkingWithId(level: string): string {
  const word = thinkingLabel(level);
  return word === level ? level : `${word}（${level}）`;
}

/** What an executor order bills, as its card says: only the harnesses' own accounts, or NyPi's
 * direct model API too, with the auxiliary services (reflection, portrait, observer, approval
 * reviewer, compaction) that come with it. */
export function billingWords(order: readonly string[]): string {
  return order.includes("native") ? "含内置直连与辅助 API" : "仅外部执行器";
}

/** Who reads each prompt, and when, in a short Chinese line: keyed by the prompt book's own
 * description (`reads` in nypi-core's prompt_book.rs), word for word. A description the book has
 * changed since has no line here and is shown as it is, in English. */
export const PROMPT_READS: Readonly<Record<string, string>> = {
  "Lucia, when she talks with you. Read at the start of every turn.": "Lucia 与你对话时使用。每轮对话开始时读取。",
  "Lucia's read-only lookup after a first reply that promised one (decision D114). Read at every lookup.": "首次回复说要去查时，Lucia 的只读查询（D114）。每次查询时读取。",
  "The opening message of a lookup: the conversation, the current status, and what Lucia already said.": "查询的开场消息：对话内容、当前状态，以及 Lucia 已经说过的话。",
  "Lucia's planning, which decides what to do, starts work, and reviews it. Read at the start of every planning step.": "Lucia 的规划：决定做什么、启动工作并审核结果。每个规划步骤开始时读取。",
  "Every task worker Lucia runs: the first part of its instructions. Read at the start of every turn.": "Lucia 运行的每个任务 Worker 的指令开头。每轮开始时读取。",
  "Baseline rules added to every worker's `<rules>` section (one rule per line).": "加入每个 Worker `<rules>` 部分的基本规则（每行一条）。",
  "Per-tool rules added to a worker's `<rules>` section when that tool is enabled (grouped under `## <name>`).": "启用某个工具时加入 Worker `<rules>` 部分的该工具规则（按 `## <name>` 分组）。",
  "Added to a worker's task brief when recent conversation exchanges are attached.": "附上最近对话时，加入 Worker 的任务简报。",
  "Added to a message the user sent with images or files (decision D141), for chat, the Principal, and a task's worker.": "你发送的消息带图片或文件时附加（D141），供 Chat、Principal 和任务的 Worker 读取。",
  "Added to a worker's task brief when the task has a vault workspace.": "任务有 Vault 工作区时，加入 Worker 的任务简报。",
  "Sent to a worker when the Principal sends a settled task back via `continue_task`.": "Principal 用 `continue_task` 退回已结束的任务时，发给 Worker。",
  "The first prompt of a task carried out by the Antigravity CLI (`agy`): the brief, how to work, and how to report.": "由 Antigravity CLI（`agy`）执行的任务的首条提示：简报、工作方式和汇报方式。",
  "Part of a coding agent's first prompt when NyPi gives it the task's Fabric MCP tools: where it runs, the tools, and the user's devices.": "NyPi 为编码 Agent 提供任务的 Fabric MCP 工具时，其首条提示的一部分：运行位置、工具和你的设备。",
  "The approval reviewer, which answers plainly safe requests before you are asked.": "审批审核员：在问你之前，先放行明显安全的请求。",
  "Follows the reviewer's role: which actions run without asking you, and which you decide.": "接在审核员角色之后：哪些操作无需问你即可执行，哪些由你决定。",
  "Sent to the reviewer with each request a worker or agy makes.": "随 Worker 或 agy 的每个请求一起发给审核员。",
  "The pinned `<task_workspace>` section shown to a worker on every turn.": "每轮都向 Worker 展示的固定 `<task_workspace>` 部分。",
  "The pinned `<project_plan>` section shown to a worker when a task serves a goal.": "任务服务于某个目标时，向 Worker 展示的固定 `<project_plan>` 部分。",
  "Introduces `<portrait>` in Chat, Principal, and Worker system prompts.": "在 Chat、Principal 和 Worker 的系统提示词中引出 `<portrait>`。",
  "Introduces `<goals>` in a worker's system prompt.": "在 Worker 的系统提示词中引出 `<goals>`。",
  "Introduces `<available_skills>` in a worker's system prompt.": "在 Worker 的系统提示词中引出 `<available_skills>`。",
  "Wraps the `<briefing_pack>` looked up before a Principal activation.": "包裹 Principal 激活前查好的 `<briefing_pack>`。",
  "Sent to Chat when the Principal calls `stimulate_chat` to tell the user something, or `ask_chairman` to put a decision to them.": "Principal 调用 `stimulate_chat` 告知你某事，或调用 `ask_chairman` 请你决定时，发给 Chat。",
  "Opening message of a Principal P0 activation when Chat hands a request up with `[[PRINCIPAL]]`.": "Chat 用 `[[PRINCIPAL]]` 上交请求时，Principal P0 激活的开场消息。",
  "Steered into a running P0 activation when the user sends another message.": "你再发一条消息时，引导进正在运行的 P0 激活。",
  "Opening message of a Principal P1 activation reviewing a settled task.": "审核已结束任务的 Principal P1 激活的开场消息。",
  "Review verdict guidance included when review rounds remain for a settled task.": "已结束任务还有审核轮次时，附上的审核结论指引。",
  "Review verdict guidance included when no review rounds remain for a settled task.": "已结束任务没有剩余审核轮次时，附上的审核结论指引。",
  "Wraps multiple settled tasks reviewed together in one Principal P1 activation.": "在一次 Principal P1 激活中一并审核多个已结束任务时的外层包装。",
  "Opening message of a Principal P1 activation for external inbound material.": "处理外部来件的 Principal P1 激活的开场消息。",
  "Opening message of a Principal P1 activation when a schedule fires.": "定时任务触发时，Principal P1 激活的开场消息。",
  "What a fired schedule's prompt is handed over in: when it was set, by whom, and its text. Read at every firing.": "交付已触发定时任务的提示时的包装：设定时间、设定者和原文。每次触发时读取。",
  "Opening message of a Global Duty Review, the Principal's own look at her duties (P2). {{digest}} is what was handed in with a review you asked for (the goals-first words of nypi goals review), and nothing in one that started by itself.": "全局履职复盘（P2，Principal 对自身职责的检视）的开场消息。手动发起时，{{digest}} 是随之交来的内容（nypi goals review 的目标优先说明）；自动开始时为空。",
  "Sent to a suspended Principal activation when it resumes with intervening decisions.": "暂停的 Principal 激活带着期间的决定恢复时，发给它。",
  "The first message of an activation that runs on a coding agent: the charter, how to reach the Principal's tools and that no other may be used, and the activation itself.": "在编码 Agent 上运行的激活的首条消息：章程、如何调用 Principal 的工具（且只能用这些），以及激活本身。",
  "Sent to NyPi's own model when a coding agent failed in the middle of an activation it had already acted on, with what was done above it.": "编码 Agent 在已经动手的激活中途失败时，连同已完成的内容发给 NyPi 自己的模型。",
  "Task prompt created when external material arrives on the inbound webhook channel.": "外部材料经入站 Webhook 到达时生成的任务提示。",
  "What nypi goals review adds to a Global Duty Review: the goals are taken first.": "nypi goals review 为全局履职复盘附加的内容：先处理目标。",
  "The look back after a finished task, which writes lessons for later.": "任务结束后的回顾，写下以后用得上的经验。",
  "Follows the finished task's steps and outcome in the look back.": "回顾时接在已结束任务的步骤和结果之后。",
  "The pass that keeps a short portrait of your lasting preferences from what you write.": "根据你写的内容，维护一份你长期偏好的简短画像。",
  "Comes before the portrait and your new messages in that pass.": "画像维护时，放在画像和你的新消息之前。",
  "How she tidies her notes during a Global Duty Review: it heads the vault's upkeep in the review's briefing pack, when there is something to file.": "全局履职复盘时整理笔记的方式：有内容要归档时，放在复盘 Briefing Pack 中 Vault 整理部分的开头。",
  "The check that watches a long task from outside and steers it when it goes wrong.": "从旁观察长时间任务、出问题时加以引导的检查。",
  "Comes before the task and its recent steps in that check.": "观察检查时，放在任务及其最近步骤之前。",
  "Added to the observer's check right after the worker's context was compacted.": "Worker 的 Context 刚被压缩后，加入观察检查。",
  "Wraps the observer's steering note when injected into a running worker.": "把观察者的引导注入正在运行的 Worker 时的外层包装。",
  "The call that shortens a long conversation or task so it fits the model.": "把过长的对话或任务压缩到模型能容纳的长度。",
  "What a first summary must hold.": "首次摘要必须包含的内容。",
  "How an earlier summary takes in what came after it.": "已有摘要如何并入之后的内容。",
  "Sent to a task that ended without a status line, when that setting is on.": "开启该设置时，发给结束时没有状态行的任务。",
  "Sent to a task that ended with Continuing without scheduling a way back.": "发给以 Continuing 结束却没有安排回来时间的任务。",
  "Inserted into `continue-nudge` when the worker has the `schedule` tool.": "Worker 有 `schedule` 工具时，插入 `continue-nudge`。",
  "Sent to a task that settled without a verified `report.md`, when that setting is on.": "开启该设置时，发给结束时没有经核验 `report.md` 的任务。",
  "Sent once to a planning step that ended without acting on what started it.": "规划步骤结束时未处理触发它的事项，发一次提醒。",
};

/** A prompt's description in the page's words, or null when the prompt book's English is newer than
 * what is here (it is then shown as it is). */
export function promptReadsWords(reads: string): string | null {
  return Object.hasOwn(PROMPT_READS, reads) ? PROMPT_READS[reads] : null;
}

/** What a part runs on with no model of its own: 与 Worker 相同. */
export function sameAs(slot: ModelSlot): string {
  return `与 ${SLOT[slot].title} 相同`;
}

/** From when a model chosen now is used, as the toast says after it is saved. Whatever is under
 * way finishes on the model it began with. */
export const APPLIES_FROM: Record<AppliesFrom, string> = {
  turn: "下一轮对话起生效",
  lookup: "下一次查询起生效",
  activation: "Principal 下一次激活起生效",
  takeover: "内置循环下次接手时生效",
  task: "下一个任务起生效",
  request: `下一次${APPROVAL}请求起生效`,
  pass: "下一次运行起生效",
};

/** Why the settings do not let the Principal's coding agent run. */
export const RUNNER_PROBLEM: Record<RunnerProblem, (agent: string) => string> = {
  notSetUp: (agent) => `尚未配置名为 ${agent} 的编码 Agent（tasks.acpAgents）。`,
  off: (agent) => `编码 Agent ${agent} 已关闭。`,
};

// What an activation is about, what a span is, what happened (decision D158).

/** What an activation is about: the user's words as they were, or what woke it, in words. */
export function topicWords(topic: Topic): string {
  switch (topic.kind) {
    case "said":
      return topic.text;
    case "review":
      return `${topic.again ? "再次审核" : "审核"}任务 ${topic.task}：${topic.name}`;
    case "reviewBatch": {
      const which = topic.goal ? `目标 ${topic.goal} 的` : "一起启动的";
      return `审核${which} ${topic.tasks.length} 个任务：${topic.tasks.join("、")}`;
    }
    case "material":
      return `归档外部材料：${topic.note}`;
    case "schedule":
      return `${SCHEDULE}：${topic.text}`;
    case "globalReview":
      return `${REVIEW}（${REVIEW_WHY[topic.why]}）`;
  }
}

/** A chat turn named by what it is, when it has no words of its own. */
const TURN_NAME: Record<TurnOrigin, string> = {
  userSay: "对话轮次",
  chatLookup: "Chat 查询",
  principalStimulus: "转达 Principal 的更新",
  other: "对话轮次",
};

/** What a model under way does now. */
export const BUSY: Record<Busy, string> = { thinking: "思考中", writing: "撰写中" };

/** Seconds as a wait reads: 4 秒, 1.5 秒, 2 分钟. */
function wait(ms: number): string {
  const s = ms / 1000;
  if (s < 60) return `${Number.isInteger(s) ? s : s.toFixed(1)} 秒`;
  return `${Math.round(s / 60)} 分钟`;
}

/** What a span of a trace is: the head of its row in the waterfall and of its detail. */
export function spanWords(label: SpanLabel): string {
  switch (label.kind) {
    case "said":
      return label.text;
    case "turn":
      return label.live ? `${TURN_NAME[label.origin]}（进行中）` : TURN_NAME[label.origin];
    case "activation":
      return `${PRIORITY[label.priority]} ${topicWords(label.topic)}`;
    case "briefing":
      return `Briefing Pack · ${label.items} 项`;
    case "model": {
      const head = label.call === null ? "模型调用" : `第 ${label.call} 次模型调用`;
      const tools = label.tools.length ? ` → ${label.tools.join("、")}` : "";
      return `${head}${tools}${label.now ? ` · ${BUSY[label.now]}` : ""}`;
    }
    case "tool":
      return label.summary ? `${label.name}：${label.summary}` : label.name;
    case "review":
      return label.sentBack.length ? `审核：退回 ${label.sentBack.join("、")}` : "审核：通过";
    case "reviewedWith":
      return `与其他任务一起审核（${label.activation}）`;
    case "evidence":
      return label.unchecked ? `${EVIDENCE}：有改动未经检查` : EVIDENCE;
    case "retry":
      return `重试 ${label.attempt}/${label.maxAttempts} · ${wait(label.delayMs)}后`;
    case "gaveUp":
      return `重试 ${label.attempts} 次后放弃`;
    case "compaction":
      return `压缩 Context · 约 ${tokens(label.tokensBefore)} token`;
    case "approval":
      return `${APPROVAL}：${label.tool}`;
    case "delivery":
      return `直接交付：${label.headline}`;
  }
}

/** How grave an alert is. */
export const ALERT_LEVEL: Record<AlertLevel, string> = { notice: "通知", warning: ALERT, error: `严重${ALERT}`, other: ALERT };

/** What a row of the raw events says happened. */
export function activityWords(what: ActivityWhat): string {
  switch (what.kind) {
    case "task":
      return what.goal;
    case "alert":
      return ALERT_LEVEL[what.level];
    case "approvalAsked":
      return `请求${APPROVAL}：${what.tool}`;
    case "approvalAnswered":
      return what.approved ? APPROVAL_DECISION.approved : APPROVAL_DECISION.denied;
    case "stoppedOnBoard":
      return "你在看板上停止了运行";
    case "steeredOnBoard":
      return "你在看板上发送了引导";
    case "answeredOnBoard":
      return `你在看板上${what.approved ? "允许" : "拒绝"}了${APPROVAL}`;
    case "reflected":
      return "反思了一个任务";
    case "fired":
      return `${SCHEDULE} ${what.schedule} 已触发`;
  }
}

/** What a note of the harness's in a task's story says. */
export function noteWords(what: NoteWhat): string {
  switch (what.kind) {
    case "stoppedOnBoard":
      return "你在看板上停止了运行";
    case "steered":
      return what.from ? `来自 ${what.from} 的引导` : "收到引导";
    case "followUp":
      return what.from ? `来自 ${what.from} 的追加消息` : "收到追加消息";
    case "memoriesAttached":
      return "附上了 Memory";
    case "alert":
      return ALERT_LEVEL[what.level];
    case "approvalAsked":
      return `请你${APPROVAL}：${what.tool}`;
    case "approvalAnswered":
      return what.approved ? APPROVAL_DECISION.approved : APPROVAL_DECISION.denied;
    case "retry":
      return `重试 ${what.attempt}/${what.maxAttempts} · ${wait(what.delayMs)}后`;
    case "cameThrough":
      return `重试 ${what.attempts} 次后成功`;
    case "gaveUp":
      return `重试 ${what.attempts} 次后放弃`;
    case "compacted":
      return `压缩 Context · 约 ${tokens(what.tokensBefore)} token`;
    case "modelChanged":
      return "换用了另一个模型";
    case "resumed":
      return `恢复运行（第 ${what.attempt} 次）`;
    case "recovered":
      return "Context 溢出后已恢复";
  }
}

/** Where a memory came from: who wrote it and in which task. The session's id is for the
 * tooltip alone (`provenanceTitle`). */
export function provenanceWords(source: Provenance): string {
  return [source.by && `来自 ${source.by}`, source.task && `任务 ${source.task}`].filter(Boolean).join(" · ");
}

export function provenanceTitle(source: Provenance): string {
  return [provenanceWords(source), source.session && `会话 ${source.session}`].filter(Boolean).join(" · ");
}

// What came of an action (decision D158).

/** What came of an action or an upload, in a few words. The `detail` beside it, when there is
 * one, is NyPi's own and is shown on a line of its own. */
export function outcomeWords(outcome: Outcome): string {
  switch (outcome.code) {
    case "done":
      return "完成";
    case "approved":
      return "已允许";
    case "denied":
      return "已拒绝";
    case "stopping":
      return "正在停止";
    case "interrupting":
      return "正在中断工具调用，运行继续";
    case "steered":
      return "引导已发送，Lucia 会在下一步前读到";
    case "cleared":
      return "已移除";
    case "decisionClosed":
      return "这项决定已结束，回复未发送";
    case "dismissalFailed":
      return "未能保存忽略操作，请重试";
    case "sent":
      return "已发送";
    case "admitted":
      return `已接纳 ${outcome.name}${outcome.execOnly ? "（仅执行任务）" : ""}`;
    case "turnedAway":
      return `已拒绝 ${outcome.name}`;
    case "modelSaved":
      return outcome.model ? `${SLOT[outcome.slot].title} 改用 ${outcome.model}` : `${SLOT[outcome.slot].title} 改用默认模型`;
    case "thinkingSaved":
      return `${SLOT[outcome.slot].title} 的思考强度改为 ${thinkingLabel(outcome.level)}`;
    case "executorSaved":
      return "已保存执行器设置";
    case "runnerOrderChanged":
      return "另一个页面已更改执行器顺序，请按最新顺序重新选择";
    case "invalidRunnerOrder":
      return "请至少启用一个执行器，每个执行器只能出现一次";
    case "reviewSaved":
      return outcome.enabled ? `${REVIEW}已开启：没有任务运行时每十分钟一次，有任务运行时每小时一次` : `${REVIEW}已关闭；仍可用 nypi review run 手动发起`;
    case "promptSaved":
      return "已保存：下次读取时生效";
    case "promptReset":
      return "已恢复内置文本";
    case "notOwnPage":
      return "只有看板自己的页面可以这样操作";
    case "staleCsrf":
      return "请重新载入看板后再试";
    case "tooLong":
      return "内容太长";
    case "notAnAction":
      return "看板不认识这个操作";
    case "gone":
      return "已不在等待：进程已继续或已结束";
    case "nothingRunning":
      return "那里没有正在运行的内容";
    case "nothingToSteer":
      return "那里没有正在运行的内容，请在对话中回复";
    case "emptyMessage":
      return "请先写点什么";
    case "hubStarting":
      return "Hub 正在启动，请稍后再试";
    case "hubNotRunning":
      return "Hub 没有运行：用 nypi hub up 启动。这个看板只显示已保存的内容";
    case "hubStopping":
      return "Hub 正在停止，消息没有发出";
    case "placeRefused":
      return "未发送：Hub 拒绝了这个位置";
    case "attachmentsMissing":
      return "未发送：附件不在 Vault 中，请重新上传";
    case "attachmentsRefused":
      return "未发送：附件没有通过检查";
    case "failed":
      return "看板处理时出错，可能什么都没有改变";
    case "notAModelSetting":
      return "这不是模型设置";
    case "needsModel":
      return `${SLOT[outcome.slot].title} 必须指定模型`;
    case "unknownModel":
      return `NyPi 不认识模型 ${outcome.model}`;
    case "notAThinkingSetting":
      return "这不是思考强度设置";
    case "unknownThinking":
      return `没有 ${outcome.level} 这一思考强度`;
    case "unknownRunner":
      return `找不到执行器 ${outcome.runner}`;
    case "runnerUnavailable":
      return RUNNER_PROBLEM[outcome.problem](outcome.agent);
    case "settingsUnreadable":
      return "设置文件无法读取，没有作任何改动";
    case "notSaved":
      return "没能保存";
    case "promptRefused":
      return "提示词没有保存";
    case "joinFailed":
      return "未能答复这个加入请求";
    case "tooLarge":
      return `文件超过 ${formatBytes(outcome.limit)}`;
    case "incomplete":
      return "文件没有完整上传";
    case "emptyFile":
      return "文件为空";
    case "fileRefused":
      return "Vault 不接受这个文件";
    case "notKept":
      return "看板未能保存该文件";
  }
}

// Installation and a completed protocol check are independent observations.
export const HARNESS_UNAVAILABLE: Record<HarnessUnavailable, string> = { quota: "额度已用尽", rateLimited: "已限流", signedOut: "需要登录" };
export const HARNESS_READINESS: Record<HarnessReadiness, string> = { disabled: "已停用", missing: "找不到程序", installed: "已安装" };
