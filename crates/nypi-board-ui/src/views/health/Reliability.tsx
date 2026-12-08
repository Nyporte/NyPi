// Reliability: retries and how many recovered, compactions, the Principal's nudges, reviews and
// how often they sent work back, unchecked changes, events dropped because the board fell behind,
// the approval reviewer's decisions, and coding agents' calls through the fabric.
import clsx from "clsx";
import type { Telemetry } from "@/api/types";
import { pct, plural } from "@/lib/format";
import { Meter } from "@/components/ui";

function Card({ title, value, sub, tone, meter }: { title: string; value: string; sub: string; tone?: string; meter?: { value: number; tone: string } }) {
  return (
    <article className="rounded-lg border bg-raised p-5 shadow-soft">
      <p className="text-xs text-ink-3">{title}</p>
      <p className={clsx("figure mt-1.5", tone)}>{value}</p>
      {meter && <Meter className="mt-4" value={meter.value} tone={meter.tone} />}
      <p className="mt-3 text-xs text-ink-2">{sub}</p>
    </article>
  );
}

export function Reliability({ t }: { t: Telemetry }) {
  const r = t.reliability;
  const rejection = r.reviews ? (r.reviewRejections * 100) / r.reviews : null;
  const reviewed = r.guardianReviews ?? 0;
  const autoApproved = r.guardianAutoApproved ?? 0;
  const escalated = r.guardianEscalated ?? 0;
  const fabricCalls = r.fabricCalls ?? 0;
  const fabricErrors = r.fabricErrors ?? 0;
  const autoShare = reviewed ? (autoApproved * 100) / reviewed : null;
  return (
    <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
      <Card
        title="重试恢复率"
        value={pct(r.recoveryPct)}
        sub={`${r.retries} 次重试中 ${r.retriesRecovered} 次恢复`}
        meter={r.recoveryPct != null ? { value: r.recoveryPct / 100, tone: r.recoveryPct < 50 ? "bg-warn" : "bg-ok" } : undefined}
      />
      <Card title="审核退回" value={pct(rejection)} sub={`${r.reviews} 次审核中 ${r.reviewRejections} 次退回任务`} meter={rejection != null ? { value: rejection / 100, tone: "bg-principal" } : undefined} />
      <Card title="未经检查的改动" value={String(r.uncheckedChanges)} tone={r.uncheckedChanges ? "text-warn" : undefined} sub="改动了文件、未经任何检查就报告完成的任务" />
      <Card title="Context 压缩" value={String(r.compactions)} sub="运行为继续而压缩 Context 的次数" />
      <Card title="Principal 提醒" value={String(r.principalNudges)} sub="Harness 要求处理其触发事项的激活次数" />
      <Card title="丢弃的事件" value={String(r.dropped)} tone={r.dropped ? "text-warn" : undefined} sub="因 Board 跟不上、已连接进程当前未能发送的事件" />
      <Card
        title="审批审核员"
        value={String(reviewed)}
        sub={`自动放行 ${autoApproved} · 转交给你 ${escalated}`}
        meter={autoShare != null ? { value: autoShare / 100, tone: "bg-accent" } : undefined}
      />
      <Card
        title="Fabric 调用"
        value={String(fabricCalls)}
        tone={fabricErrors ? "text-warn" : undefined}
        sub={`${plural(fabricErrors, "个错误")}，来自编码 Agent 对你设备的调用`}
      />
    </div>
  );
}
