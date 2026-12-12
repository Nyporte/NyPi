// The span inspector (spec §4.3): what one step of a trace was, by plane. Chat shows its turn;
// the Principal its trigger, Briefing Pack, and steps; a Worker its overview, brief, findings,
// plan, and steps; evidence puts the task's 执行报告 beside its 核验记录.
import { focusLabel } from "@/lib/places";
import { ArrowUpRight } from "lucide-react";
import { useState } from "react";
import { Link } from "react-router-dom";
import type { TraceSpan } from "@/api/types";
import { cost, duration, stamp, tokens } from "@/lib/format";
import { ACTIVATION_KIND, APPROVAL, APPROVAL_DECISION, EVIDENCE, PRIORITY, REPORT, SPAN_KIND, spanWords } from "@/lib/words";
import { Markdown } from "../Markdown";
import { CodeBlock, PlaneTag, StatusTag } from "../ui";
import { ActivationSteps } from "./ActivationSteps";
import { BriefingPack } from "./Briefing";
import { ChatTurnDetail } from "./ChatTurnDetail";
import { Evidence } from "./Evidence";
import { Block, Facts, UsageGrid } from "./parts";
import { Story } from "./Story";

function refLink(span: TraceSpan): string | null {
  if (!span.refId) return null;
  if (span.kind === "activation" || span.plane === "principal" && span.refId.startsWith("a-")) return `/activation/${encodeURIComponent(span.refId)}`;
  if (span.kind === "task") return `/task/${encodeURIComponent(span.refId)}`;
  if (span.kind === "turn") return `/?turn=${encodeURIComponent(span.refId)}`;
  return null;
}

function WorkerTabs({ d }: { d: Extract<TraceSpan["detail"], { kind: "worker" }> }) {
  const tabs = [
    ["overview", "概览"],
    ["brief", "简报"],
    ["findings", "发现"],
    ["plan", "计划"],
    ["steps", "步骤"],
  ].filter(([id]) => (id === "brief" ? d.brief : id === "findings" ? d.findings : id === "plan" ? d.plan : true));
  const [tab, setTab] = useState("overview");
  return (
    <div>
      <div className="segmented mb-4">
        {tabs.map(([id, label]) => (
          <button key={id} type="button" aria-pressed={tab === id} onClick={() => setTab(id)}>
            {label}
          </button>
        ))}
      </div>
      {tab === "overview" && (
        <div className="space-y-4">
          <Facts
            items={[
              ["任务", <Link className="link" to={`/task/${encodeURIComponent(d.taskId)}`}>{d.taskId}</Link>],
              ["状态", <StatusTag status={d.state} />],
              ["位置", focusLabel(d.place) || "—"],
              ["轮次", String(Math.max(1, d.rounds))],
            ]}
          />
          {d.prompt && <CodeBlock label="提示" text={d.prompt} maxHeight={200} />}
        </div>
      )}
      {tab === "brief" && d.brief && <Markdown text={d.brief} variant="ui" />}
      {tab === "findings" && d.findings && <Markdown text={d.findings} variant="ui" />}
      {tab === "plan" && d.plan && (
        <div>
          <p className="mb-2 font-mono text-2xs text-ink-3">{d.plan.path}</p>
          <Markdown text={d.plan.text} variant="ui" />
        </div>
      )}
      {tab === "steps" && <Story steps={d.steps} />}
    </div>
  );
}

export function SpanDetail({ span }: { span: TraceSpan }) {
  const d = span.detail;
  const link = refLink(span);
  const hasUsage = span.inputTokens + span.cacheReadTokens + span.outputTokens > 0 || span.cost > 0;
  return (
    <div>
      <header className="pb-3">
        <div className="flex items-center gap-2">
          <PlaneTag plane={span.plane} />
          <span className="text-2xs text-ink-3">· {SPAN_KIND[span.kind]}</span>
          <span className="flex-1" />
          <StatusTag status={span.status} />
        </div>
        <h2 className="h-pane mt-2">{spanWords(span.label)}</h2>
        <p className="num mt-1 text-xs text-ink-3">
          {stamp(span.at)} · {duration(span.durationMs)}
          {span.cost > 0 && ` · ${cost(span.cost)}`}
          {link && (
            <>
              {" · "}
              <Link to={link} className="inline-flex items-center gap-0.5 font-medium text-ink-2 hover:text-ink">
                打开 {span.refId}
                <ArrowUpRight className="h-3 w-3" />
              </Link>
            </>
          )}
        </p>
      </header>
      <div className="divide-y divide-ink/[0.06] border-t">
        {d.kind === "chat" && <ChatTurnDetail turn={d} />}
        {d.kind === "principal" && (
          <>
            <Block title="触发" aside={`${PRIORITY[d.priority]} · ${ACTIVATION_KIND[d.triggerKind]}`}>
              <CodeBlock text={d.trigger} maxHeight={220} />
            </Block>
            {(d.summary || d.disposition) && (
              <Block title="处置">
                {d.summary && <p className="text-sm text-ink">{d.summary}</p>}
                {d.disposition && <p className="mt-1 font-mono text-xs text-ink-3">{d.disposition}</p>}
              </Block>
            )}
            <Block title="步骤" aside={d.steps.length}>
              <ActivationSteps steps={d.steps} />
            </Block>
          </>
        )}
        {d.kind === "briefing" && (
          <Block title="Briefing Pack" aside={`${d.items.length} 项`}>
            <BriefingPack items={d.items} tookMs={d.tookMs} />
          </Block>
        )}
        {d.kind === "worker" && (
          <Block title="Worker">
            <WorkerTabs key={d.taskId} d={d} />
          </Block>
        )}
        {d.kind === "evidence" && (
          <Block title={`${REPORT}与${EVIDENCE}`}>
            <Evidence report={d.report} manifest={d.manifest} verifiedRefs={d.verifiedRefs} unknownRefs={d.unknownRefs} uncheckedChange={d.uncheckedChange} />
          </Block>
        )}
        {d.kind === "tool" && (
          <Block title="工具输入输出" aside={d.device ?? undefined}>
            <div className="space-y-3">
              <p className="font-mono text-sm font-medium text-ink">{d.name}</p>
              {d.timedOut && <span className="tag tag-warn">已超时</span>}
              <CodeBlock label="参数" text={d.arguments} maxHeight={220} />
              <CodeBlock label="输出" text={d.output || "—"} tone={d.isError ? "err" : undefined} />
            </div>
          </Block>
        )}
        {d.kind === "review" && (
          <Block title="审核">
            <p className={d.accepted ? "text-sm font-medium text-ok" : "text-sm font-medium text-warn"}>{d.accepted ? "已通过" : "已退回"}</p>
            {d.summary && <p className="mt-1 text-sm text-ink-2">{d.summary}</p>}
          </Block>
        )}
        {d.kind === "delivery" && (
          <Block title="直接交付">
            <p className="text-sm font-medium text-ink">{d.headline}</p>
            <ul className="mt-1.5 list-disc space-y-0.5 pl-5 text-sm text-ink-2">
              {d.mustConvey.map((m, i) => (
                <li key={i}>{m}</li>
              ))}
            </ul>
            <p className="mt-2 text-xs text-ink-3">未经审核直接交给 Chat（审核策略：direct）</p>
          </Block>
        )}
        {d.kind === "retry" && (
          <Block title="重试">
            <p className="text-sm text-ink">
              第 {d.attempt}/{d.maxAttempts} 次，等待 {duration(d.delayMs)} 后
            </p>
            <CodeBlock className="mt-2" text={d.error} tone="err" />
          </Block>
        )}
        {d.kind === "compaction" && (
          <Block title="压缩 Context">
            <p className="text-sm text-ink">{d.reason}</p>
            {d.tokensBefore > 0 && <p className="num mt-1 text-sm text-ink-2">压缩前约 {tokens(d.tokensBefore)} token</p>}
          </Block>
        )}
        {d.kind === "approval" && (
          <Block title={APPROVAL} aside={APPROVAL_DECISION[d.decision]}>
            <p className="font-mono text-sm text-ink">{d.tool}</p>
            <p className="mt-1 text-sm text-ink-2">{d.summary}</p>
            {d.note && <p className="mt-1.5 text-xs text-ink-3">{d.note}</p>}
          </Block>
        )}
        {hasUsage && (
          <Block title="用量">
            <UsageGrid model={span.model} ms={span.durationMs} input={span.inputTokens} cacheRead={span.cacheReadTokens} cacheWrite={span.cacheWriteTokens} output={span.outputTokens} dollars={span.cost} />
          </Block>
        )}
      </div>
    </div>
  );
}
