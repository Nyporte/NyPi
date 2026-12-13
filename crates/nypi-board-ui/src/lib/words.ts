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
      return `${SLOT[outcome.slot].title} 的思考强度改为 ${outcome.level}`;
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
