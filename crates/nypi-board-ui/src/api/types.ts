// The board's wire types. This file mirrors crates/nypi-board-proto (lib.rs, planes.rs, traces.rs,
// brain.rs, telemetry.rs, settings.rs) and must change with it. JSON is camelCase; a Rust Option is null or absent.

// ---- lib.rs ----------------------------------------------------------------------------------

export interface Now {
  inbox: InboxItem[];
  processes: Process[];
  today: Today;
  upcoming: Upcoming[];
  graph?: TaskNode[];
  devices?: DeviceCard[];
  vault?: VaultNote[];
  planes?: Planes;
  campaigns?: GoalGroup[];
}

export interface TaskNode {
  id: string;
  goal: string;
  /** `running`, `waiting`, `blocked`, `done`, ... */
  state: string;
  depth: number;
  place: string;
  waits?: string | null;
  workspace?: string | null;
  process?: string | null;
  goalId?: string | null;
  activation?: string | null;
}

export interface DeviceCard {
  name: string;
  /** `computer`, `android`, `iphone`. */
  kind: string;
  system: string;
  version: string;
  connected: boolean;
  since: string;
  tools: string[];
  paired: string[];
  running: number;
  /** The coding agents it hosts (D110), and whether each can start there now. */
  harnesses?: HarnessBadge[];
}

export interface HarnessBadge {
  name: string;
  available: boolean;
}

export interface VaultNote {
  path: string;
  modified: string;
}

export interface TaskRef {
  id: string;
  goal: string;
}

export type InboxItem =
  | {
      kind: "approval";
      id: string;
      process: string;
      agent: string;
      tool: string;
      summary: string;
      reason: string;
      task: TaskRef | null;
      since: string;
    }
  | { kind: "blocked"; task: TaskRef; question: string; since: string }
  | { kind: "stuck"; task: TaskRef; state: string; note: string; since: string }
  | { kind: "alert"; key: string; level: string; message: string; since: string }
  | {
      kind: "join";
      id: string;
      /** `machine` or `browser`. */
      asker: string;
      name: string;
      system: string;
      from: string;
      code: string;
      expires: string;
    };

/** `InboxItem::key` in lib.rs. */
export function inboxKey(item: InboxItem): string {
  switch (item.kind) {
    case "approval":
      return `approval:${item.id}`;
    case "blocked":
      return `blocked:${item.task.id}@${item.since}`;
    case "stuck":
      return `stuck:${item.task.id}@${item.since}`;
    case "alert":
      return `alert:${item.key}`;
    case "join":
      return `join:${item.id}`;
  }
}

export interface Process {
  id: string;
  pid: number;
  frontEnd: string;
  agent: string;
  model: string;
  cwd: string;
  sessionId: string;
  connectedAt: string;
  task: TaskRef | null;
  step: Step;
  contextTokens: number;
  contextWindow: number;
  runCost: number;
  runStarted: string | null;
  dropped: number;
}

export type Step =
  | { kind: "idle" }
  | { kind: "waiting"; since: string }
  | { kind: "thinking"; since: string }
  | { kind: "writing"; since: string; tail: string }
  | { kind: "tool"; since: string; name: string; summary: string }
  | { kind: "retrying"; since: string; attempt: number; maxAttempts: number; delayMs: number; error: string }
  | { kind: "compacting"; since: string; reason: string }
  | { kind: "approval"; since: string; id: string; tool: string };

export interface Today {
  done: number;
  blocked: number;
  failed: number;
  continuing: number;
  toolCalls: number;
  toolFailures: number;
  retries: number;
  retriesRecovered: number;
  /** Input not read from the provider's cache. */
  tokensIn: number;
  tokensOut: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  cost: number;
  chatCost: number;
  principalCost: number;
  workerCost: number;
  cacheHitPct: number | null;
  errors: number;
  costWeekAverage: number;
}

export interface Upcoming {
  at: string;
  label: string;
}

export interface TaskDetail {
  id: string;
  goal: string;
  prompt: string;
  /** done, blocked, failed, continuing, running, stalled, cancelled, planned. */
  state: string;
  note: string;
  owner: string;
  origin: string;
  created: string;
  updated: string;
  attempts: number;
  parent: TaskRef | null;
  children: TaskRef[];
  tokensIn: number;
  tokensOut: number;
  cost: number;
  steps: StoryStep[];
  live: string | null;
  flight?: PlaneLive | null;
  goalId?: string | null;
  activation?: string | null;
  place?: string;
  plan?: PinnedNote | null;
  workspace?: string | null;
  brief?: string | null;
  findings?: string | null;
  rounds?: number;
  report?: string | null;
  manifest?: string | null;
  verifiedRefs?: string[];
  unknownRefs?: string[];
  uncheckedChange?: boolean;
}

export type Tone = "plain" | "good" | "warning" | "bad";

export type StoryStep =
  | { kind: "prompt"; at: string; text: string; from: string }
  | {
      kind: "said";
      at: string;
      model: string;
      text: string;
      thinking: string;
      tokensIn: number;
      tokensOut: number;
      cost: number;
      error: string | null;
    }
  | {
      kind: "tool";
      at: string;
      callId: string;
      name: string;
      summary: string;
      arguments: string;
      output: string | null;
      truncated: boolean;
      isError: boolean;
      durationMs: number | null;
      device?: string | null;
    }
  | { kind: "steer"; at: string; text: string }
  | { kind: "review"; at: string; activation: string; accepted: boolean; summary: string }
  | { kind: "note"; at: string; tone: Tone; title: string; detail: string }
  | { kind: "child"; at: string; task: TaskRef; state: string }
  | { kind: "ended"; at: string; status: string; text: string; answer: string };

export interface ActivityRow {
  at: string;
  /** task, alert, approval, trigger, reflection, dmn. */
  kind: string;
  title: string;
  detail: string;
  task: TaskRef | null;
  state: string | null;
  agent: string;
  origin: string;
}

export interface Topology {
  groups: TopoGroup[];
  nodes: TopoNode[];
  edges: TopoEdge[];
}

export interface TopoGroup {
  id: string;
  title: string;
  note: string;
}

export interface TopoNode {
  id: string;
  group: string;
  name: string;
  role: string;
  source: string;
  state: NodeState;
  status: string;
  facts: Fact[];
  link: string | null;
}

export interface Fact {
  label: string;
  value: string;
}

export type NodeState = "active" | "ready" | "absent" | "off" | "down";

export interface TopoEdge {
  from: string;
  to: string;
  label: string;
  kind: EdgeKind;
  active: boolean;
}

export type EdgeKind = "message" | "work" | "watch" | "record" | "notice";

export type Action =
  | { action: "approve"; id: string }
  | { action: "deny"; id: string; reason: string | null }
  | { action: "stop"; process: string }
  | { action: "interruptTool"; process: string }
  | { action: "message"; process: string; text: string }
  | { action: "acknowledge"; key: string }
  | { action: "say"; text: string; device?: string; folder?: string }
  | { action: "typing"; text: string }
  | { action: "admit"; code: string; execOnly: boolean }
  | { action: "refuse"; code: string }
  | { action: "setModel"; key: string; model: string | null }
  | { action: "setThinking"; key: string; level: string }
  | { action: "savePrompt"; name: string; text: string }
  | { action: "resetPrompt"; name: string };

export interface ActionResult {
  ok: boolean;
  message: string;
}

export type LiveEvent =
  | { event: "now"; now: Now }
  | { event: "task"; task: TaskDetail }
  | { event: "delta"; process: string; text: string }
  | { event: "chat"; chat: ChatView }
  | { event: "activation"; activation: ActivationDetail; principal: PrincipalCard }
  | { event: "plane"; live: PlaneLive }
  | { event: "planeDelta"; plane: string; id: string; seq: number; thinking: boolean; text: string }
  | { event: "planeTool"; plane: string; id: string; seq: number; tool: ToolLive }
  | { event: "planeEnd"; plane: string; id: string; cancelled: boolean }
  /** The traces that changed (`traces=1`, decision D122), each whole; `removed` gone though not
   * old; `resync` when the stream missed some and the list must be read again. */
  | { event: "traces"; traces: TraceSummary[]; removed: string[]; resync: boolean };

// ---- planes.rs -------------------------------------------------------------------------------

export interface Planes {
  chat: ChatCard;
  principal: PrincipalCard;
}

export interface ChatCard {
  on: boolean;
  model: string;
  lastAt: string | null;
  lastSaid: string;
  lastReply: string;
  turnsToday: number;
  readsToday: number;
  timeoutsToday: number;
  signalsToday: number;
  live: PlaneLive | null;
}

export interface PlaneLive {
  /** `chat`, `principal`, or `worker`. */
  plane: string;
  id: string;
  /** `Thinking`, `Writing`, `Reading <tool>`, `Calling <tool>`, or `idle`. */
  step: string;
  tail: string;
  at: string;
  origin: string;
  model: string;
  startedAt: string;
  thinking: string;
  thinkingNow: boolean;
  text: string;
  tools: ToolLive[];
  seq: number;
}

export interface ToolLive {
  callId: string;
  name: string;
  summary: string;
  /** `running`, `ok`, or `failed`. */
  status: string;
  durationMs: number | null;
  outputTail: string;
}

export const OUTPUT_TAIL_LINES = 24;
export const OUTPUT_TAIL_BYTES = 2048;
/** How much of the reply's end `tail` keeps (`TAIL_CHARS`). */
export const TAIL_CHARS = 600;

export interface PrincipalCard {
  on: boolean;
  model: string;
  active: ActivationCard | null;
  suspended: ActivationCard[];
  queued: ActivationCard[];
  decisionsToday: number;
  costToday: number;
  live: PlaneLive | null;
}

export interface ActivationCard {
  id: string;
  /** `P0 User`, `P1 Event`, `P2 Idle`. */
  priority: string;
  kind: string;
  topic: string;
  steps: number;
  created: string;
}

export interface GoalGroup {
  goal: GoalCard | null;
  tasks: TaskNode[];
}

export interface GoalCard {
  id: string;
  /** `short`, `medium`, `long`. */
  term: string;
  text: string;
  done: boolean;
  due: string | null;
  next: string | null;
  project: string | null;
  plan: string | null;
  tasks: number;
  lastTask: string | null;
}

export interface ChatView {
  model: string | null;
  turns: ChatTurn[];
  live: PlaneLive | null;
}

export interface ChatTurn {
  turnId: string;
  at: string;
  /** `userSay`, `chatLookup` (D114: the lookup that follows a reply), or `principalStimulus`. */
  origin: string;
  /** A `chatLookup` turn's `userSay` turn. */
  parentTurnId: string | null;
  /** Milliseconds to the first character the user saw (D114); 0 before. */
  ttftMs: number;
  focus: string | null;
  userText: string | null;
  stimulus: StimulusView | null;
  recalledMemories: string[];
  thinking: string;
  toolCalls: ChatToolCall[];
  signals: SignalPill[];
  replyText: string;
  skipped: boolean;
  tokens: number;
  cost: number;
  model: string;
  durationMs: number;
  inputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  traceId: string | null;
  /** What opens beneath the reply (D114). */
  attachments: TurnAttachment[];
}

/** One thing beneath a chat reply that opens in the inspector (D114). */
export type TurnAttachment =
  | { kind: "report"; taskId: string; title: string; hasReportMd: boolean; chars: number }
  | { kind: "evidence"; taskId: string; verified: number; unknown: number; changes: number; uncheckedChange: boolean }
  | { kind: "vaultNote"; path: string; label: string }
  | { kind: "artifact"; artifactKind: string; label: string; target: string }
  | { kind: "lookups"; count: number; tools: string[]; errors: number; timedOut: number };

export interface StimulusView {
  activation: string;
  kind: string;
  headline: string;
  mustConvey: string[];
  askUser: string | null;
  vaultRef: string | null;
  /** The ledger tasks it tells of (D114). */
  taskIds: string[];
  artifacts: ArtifactView[];
}

/** A note, file, or link the Principal attached. `kind`: `vault`, `file`, or `url`. */
export interface ArtifactView {
  kind: string;
  label: string;
  target: string;
}

export interface ChatToolCall {
  name: string;
  arguments: string;
  durationMs: number;
  output: string;
  timedOut: boolean;
  isError: boolean;
}

export interface SignalPill {
  topic: string;
  urgency: string;
  activation: string;
}

export interface PrincipalView {
  card: PrincipalCard;
  activations: ActivationRow[];
}

export interface ActivationRow {
  id: string;
  priority: string;
  kind: string;
  topic: string;
  /** `queued`, `active`, `suspended`, `joined`, `finished`. */
  state: string;
  created: string;
  finished: string | null;
  summary: string;
  tokens: number;
  cost: number;
  tasks: string[];
  goals: string[];
  stimulatedChat: boolean;
  disposition: string;
}

export interface ActivationDetail {
  row: ActivationRow;
  trigger: string;
  started: string | null;
  steps: ActivationStep[];
  briefing: BriefingView | null;
}

export interface BriefingView {
  tookMs: number;
  items: BriefingItemView[];
}

export interface BriefingItemView {
  kind: string;
  title: string;
  path: string | null;
  text: string;
  links: string[];
}

export type ActivationStep =
  | {
      kind: "said";
      at: string;
      thinking: string;
      text: string;
      calls: string[];
      stopped: boolean;
      model?: string;
      durationMs?: number;
      usage?: Usage;
    }
  | {
      kind: "tool";
      at: string;
      name: string;
      arguments: string;
      output: string;
      durationMs: number;
      isError: boolean;
      task: string | null;
    }
  | { kind: "stimulus"; at: string; stimulus: StimulusView }
  | { kind: "suspended"; at: string; by: string; stepCount: number }
  | { kind: "resumed"; at: string; delta: string }
  | { kind: "nudged"; at: string; text: string }
  | { kind: "joined"; at: string; activation: string; topic: string }
  | { kind: "finished"; at: string; summary: string; tokens: number; cost: number };

export interface VaultView {
  goals: GoalCard[];
  folders: VaultFolder[];
}

export interface VaultFolder {
  name: string;
  notes: VaultNote[];
}

export interface VaultNoteText {
  path: string;
  modified: string;
  text: string;
}

export interface PinnedNote {
  path: string;
  text: string;
}

// ---- traces.rs -------------------------------------------------------------------------------

export interface TraceList {
  traces: TraceSummary[];
  total: number;
}

export interface Usage {
  inputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  cost: number;
}

export interface TraceSummary {
  id: string;
  title: string;
  /** `user`, `schedule`, `webhook`, `dmn`, or `direct`. */
  origin: string;
  /** `running`, `ok`, `error`, `waiting`, `cancelled`. */
  status: string;
  startedAt: string;
  endedAt: string | null;
  durationMs: number;
  planes: string[];
  totalCost: number;
  inputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  cacheHitPct: number | null;
  hasError: boolean;
  hasRetry: boolean;
  uncheckedChange: boolean;
  slow: boolean;
  rounds: number;
  spanCount: number;
  rootTurnId: string | null;
  turnIds: string[];
  tasksCount: number;
  activationsCount: number;
}

export interface TraceDetail {
  summary: TraceSummary;
  spans: TraceSpan[];
}

export interface TraceSpan {
  id: string;
  parentId: string | null;
  depth: number;
  /** `chat`, `principal`, `worker`, or `harness`. */
  plane: string;
  kind: string;
  label: string;
  model: string;
  status: string;
  at: string;
  startMs: number;
  durationMs: number;
  cost: number;
  inputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  isError: boolean;
  refId: string | null;
  detail: SpanPayload;
}

export type SpanPayload =
  | { kind: "none" }
  | {
      kind: "chat";
      origin: string;
      focus: string | null;
      userText: string | null;
      stimulus: StimulusView | null;
      recalledMemories: string[];
      thinking: string;
      toolCalls: ChatToolCall[];
      signals: SignalPill[];
      replyText: string;
      skipped: boolean;
    }
  | {
      kind: "principal";
      priority: string;
      triggerKind: string;
      topic: string;
      trigger: string;
      summary: string;
      disposition: string;
      steps: ActivationStep[];
    }
  | { kind: "briefing"; tookMs: number; items: BriefingItemView[] }
  | {
      kind: "worker";
      taskId: string;
      goal: string;
      state: string;
      prompt: string;
      place: string;
      brief: string | null;
      findings: string | null;
      plan: PinnedNote | null;
      rounds: number;
      steps: StoryStep[];
    }
  | {
      kind: "evidence";
      report: string | null;
      manifest: string | null;
      verifiedRefs: string[];
      unknownRefs: string[];
      uncheckedChange: boolean;
    }
  | {
      kind: "tool";
      name: string;
      arguments: string;
      output: string;
      isError: boolean;
      timedOut: boolean;
      device: string | null;
    }
  | { kind: "review"; accepted: boolean; summary: string }
  | { kind: "delivery"; headline: string; mustConvey: string[] }
  | { kind: "retry"; attempt: number; maxAttempts: number; delayMs: number; error: string }
  | { kind: "compaction"; reason: string; detail: string }
  | { kind: "approval"; tool: string; summary: string; decision: string };

// ---- brain.rs --------------------------------------------------------------------------------

export interface BrainSummary {
  agent: string;
  vaultNotes: number;
  vaultUpdated: string | null;
  memories: number;
  memoryUpdated: string | null;
  portraitTraits: number;
  portraitUpdated: string | null;
  selfBytes: number;
  selfUpdated: string | null;
  reflections: number;
  reflectionsUpdated: string | null;
  dmnToday: number;
  dmnBudget: number | null;
  assets: number;
  outboxPending: number;
  outboxSent: number;
  specialists: number;
  schedules: number;
}

export interface MemoryList {
  memories: MemoryItem[];
  total: number;
}

export interface MemoryItem {
  id: string;
  text: string;
  sensitive: boolean;
  kind: string;
  tags: string[];
  importance: number;
  created: string;
  lastRecalled: string | null;
  recalls: number;
  source: string;
}

export interface PortraitView {
  traits: PortraitTrait[];
  updated: string | null;
}

export interface PortraitTrait {
  id: string;
  category: string;
  text: string;
  shown: number;
  created: string;
  updated: string;
  evidence: EvidenceQuote[];
}

export interface EvidenceQuote {
  at: string;
  quote: string;
}

export interface SelfView {
  agent: string;
  text: string;
  modified: string | null;
  bytes: number;
  reflections: ReflectionItem[];
}

export interface ReflectionItem {
  at: string;
  title: string;
  task: string | null;
  text: string;
  proposals: string[];
}

export interface DmnView {
  enabled: boolean;
  budgetPerDay: number | null;
  usedToday: number;
  costToday: number;
  passes: DmnPass[];
}

export interface DmnPass {
  at: string;
  why: string;
  outcome: string;
  tokens: number;
  cost: number;
  task: string | null;
  note: string | null;
  traceId: string | null;
}

export interface AssetsView {
  assets: AssetItem[];
  outbox: OutboxItem[];
  specialists: SpecialistItem[];
}

export interface AssetItem {
  id: string;
  kind: string;
  steward: string;
  name: string;
  identifier: string;
  secretRefs: string[];
  renewsAt: string | null;
  notes: string;
  updatedAt: string;
}

export interface OutboxItem {
  id: string;
  at: string;
  level: string;
  source: string;
  text: string;
  task: string | null;
  /** `pending`, `sent`, `seen`, `failed`. */
  status: string;
  delivered: string[];
  failed: string[];
  attempts: number;
  lastAttempt: string | null;
}

export interface SpecialistItem {
  name: string;
  /** `native` or `external`. */
  kind: string;
  description: string;
  domain: string;
  model: string | null;
  tools: string[];
}

export interface SchedulesView {
  schedules: ScheduleItem[];
}

export interface ScheduleItem {
  id: string;
  triggerKind: string;
  trigger: string;
  /** `notify` or `prompt`. */
  action: string;
  text: string;
  by: string;
  place: string;
  repeat: boolean;
  finished: boolean;
  created: string;
  lastFired: string | null;
  nextFire: string | null;
  fired: number;
  goalId: string | null;
  lastActivation: string | null;
  lastTrace: string | null;
}

// ---- telemetry.rs ----------------------------------------------------------------------------

export interface Telemetry {
  days: number;
  daily: DailyBucket[];
  byPlane: PlaneMetrics[];
  byModel: ModelMetrics[];
  tools: ToolMetrics[];
  reliability: ReliabilityMetrics;
}

export interface DailyBucket {
  day: string;
  chatCost: number;
  principalCost: number;
  workerCost: number;
  inputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  cacheHitPct: number | null;
  turns: number;
  activations: number;
  tasksDone: number;
  tasksFailed: number;
  errors: number;
}

export interface PlaneMetrics {
  plane: string;
  calls: number;
  cost: number;
  inputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  cacheHitPct: number | null;
  avgLatencyMs: number | null;
  errors: number;
  timeouts: number;
}

export interface ModelMetrics {
  model: string;
  calls: number;
  cost: number;
  inputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  cacheHitPct: number | null;
  avgLatencyMs: number | null;
  errors: number;
}

export interface ToolMetrics {
  name: string;
  planes: string[];
  calls: number;
  errorPct: number;
  timeoutPct: number;
  p50Ms: number;
  p95Ms: number;
  maxMs: number;
}

export interface ReliabilityMetrics {
  retries: number;
  retriesRecovered: number;
  recoveryPct: number | null;
  compactions: number;
  principalNudges: number;
  reviews: number;
  reviewRejections: number;
  uncheckedChanges: number;
  dropped: number;
  /** The approval reviewer's decisions (D109), and the fabric's calls (D110). */
  guardianReviews?: number;
  guardianAutoApproved?: number;
  guardianEscalated?: number;
  fabricCalls?: number;
  fabricErrors?: number;
}

// ---- settings.rs -----------------------------------------------------------------------------

export interface SettingsView {
  models: ModelSetting[];
  catalog: ModelChoice[];
  levels: string[];
  prompts: PromptSetting[];
}

export interface ModelSetting {
  key: string;
  title: string;
  about: string;
  model?: string | null;
  fallback?: string | null;
  thinkingKey?: string | null;
  thinking?: string | null;
}

export interface ModelChoice {
  reference: string;
  name: string;
  provider: string;
  ready: boolean;
  reasoning: boolean;
  contextWindow: number;
}

export interface PromptSetting {
  name: string;
  title: string;
  reads: string;
  text: string;
  builtin: string;
  edited: boolean;
  placeholders?: string[];
}
