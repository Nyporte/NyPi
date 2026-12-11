// The page's words for what the board sends as facts (decision D148). The wire carries a plane, a
// standing, a step, a trigger in its parts, a model slot; this one module says each of them in the
// page's language. Every table is keyed by the wire's own union, so a fact that gains a member and
// has no word here fails `npm run typecheck`: nothing is shown "as it came", and no view keeps a
// table of its own.
import type {
  ActivationKind,
  ActivationPriority,
  ActivationState,
  ActivityKind,
  AppliesFrom,
  ApprovalDecision,
  BriefingKind,
  CommandWhen,
  EdgeKind,
  GoalTerm,
  InboxItem,
  ModelSlot,
  NodeState,
  OutboxStatus,
  Plane,
  ReviewOutcome,
  ReviewWhy,
  RunEnd,
  RunnerProblem,
  ScheduleAction,
  ScheduleTrigger,
  SpanKind,
  SpecialistKind,
  Step,
  TaskStanding,
  TraceOrigin,
  TraceStatus,
  TurnOrigin,
  Weekday,
} from "@/api/types";
import { stamp } from "./format";

/** One name for each thing, wherever the page says it. */
export const REVIEW = "全局履职复盘";
export const APPROVAL = "审批";
const ALERT = "警报";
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

/** Why a task shows as stuck, when its own note says nothing. */
export function stuckWords(state: TaskStanding): string {
  if (state === "interrupted") return "运行它的进程在任务完成前就结束了。";
  if (state === "stalled") return "任务已有一段时间没有进展。";
  return STATUS[state];
}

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

/** What one span of a trace is. */
export const SPAN_KIND: Record<SpanKind, string> = {
  turn: "对话轮次",
  activation: "激活",
  briefing: "Briefing Pack",
  task: "任务",
  tool: "工具调用",
  review: "审核",
  delivery: "直接交付",
  evidence: "Evidence Manifest",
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
  blocked: "任务在问你",
  stuck: "任务停滞",
};

/** How far ahead a goal looks. */
export const GOAL_TERM: Record<GoalTerm, string> = { short: "本周", medium: "本季度", long: "长期" };

/** How a specialist runs. */
export const SPECIALIST_KIND: Record<SpecialistKind, string> = { native: "内置", external: "外部程序（已停用）" };

/** The System map: how a module is, and what goes over a connection. */
export const NODE_STATE: Record<NodeState, string> = { active: "工作中", ready: "就绪", absent: "未运行", off: "已关闭", down: "故障" };
export const EDGE_KIND: Record<EdgeKind, string> = { message: "消息", work: "工作", watch: "观察", record: "记录", notice: "通知" };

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
