// The fleet (`/health`, decision D167), with the hub's processes and each task at its reported
// destination. Its head reads the overview and the schedules again on demand (刷新). Today's API cost
// leads to Economics, and says when what it counts came only from the auxiliary services (reflection,
// portrait, observer, approval reviewer, compaction: no plane made a metered call). The hub's two
// executor orders lead to their cards in Settings. A blocked task is cancelled only on a second press.
import { RotateCw, X } from "lucide-react";
import { Link } from "react-router-dom";
import { act } from "@/api/client";
import type { Action, DeviceCard, InboxItem, Now, Overview, ScheduleItem, SchedulesView, TaskNode } from "@/api/types";
import { JoinRequests, AlertRows } from "@/components/needs/Needs";
import { Button, Empty, ErrorNote, SectionTitle, Skeleton, TwoStepButton } from "@/components/ui";
import { ago, cost } from "@/lib/format";
import { modelCardHref } from "@/lib/routes";
import { formatBytes } from "@/lib/userAttachments";
import { type Loaded, useApi } from "@/lib/useApi";
import { HARNESS_UNAVAILABLE, DEVICE_ADMISSION, MACHINE_KIND, DEVICE_ROLE, FLEET_APPROVAL, PLANE, STATUS, runnerOrderText, stepWords, thinkingLabel } from "@/lib/words";
import { useBoard } from "@/store";

/** The action that cancels a blocked task: the exact record drawn, by its id and since when it is
 * blocked, so a task that has moved on since refuses it. */
export function cancelBlockedAction(task: TaskNode & { blockedSince: string }): Action {
  return { action: "cancelBlocked", task: task.id, since: task.blockedSince };
}

/** Reads the fleet's two sources again: the overview and the schedules. */
export function refreshFleet(...sources: readonly Pick<Loaded<unknown>, "reload">[]): void {
  for (const source of sources) source.reload();
}

/** Who spent today's API money, in words: the planes that made metered calls; else, when there was
 * spending all the same, the auxiliary services; else nothing yet. */
export function apiSpendWords(o: Pick<Overview, "apiCostToday" | "apiPlanesToday">): string {
  if (o.apiPlanesToday.length) return `今日有 API 调用的平面 · ${o.apiPlanesToday.map((x) => PLANE[x]).join("、")}`;
  return o.apiCostToday > 0 ? "含辅助服务（反思/画像/观察者/守卫/压缩）" : "今日有 API 调用的平面 · 暂无记录";
}

/** A blocked task's cancel: asked twice, and still while it is on its way. */
function CancelBlocked({ task }: { task: TaskNode & { blockedSince: string } }) {
  // The button holds itself while the cancel is under way, and stops listening once the task's row
  // is gone.
  return <TwoStepButton size="sm" icon={<X className="h-3 w-3" />} armedLabel="确认取消？" onConfirm={() => act(cancelBlockedAction(task), { done: "已取消任务" })}>取消任务</TwoStepButton>;
}

/** A cancellation names the exact blocked record that was drawn. */
function Tasks({ tasks }: { tasks: TaskNode[] }) {
  return <ul className="divide-y">{tasks.map(t => <li key={t.id} className="flex items-baseline gap-2 py-1.5 text-sm">
    <span className="shrink-0 text-xs text-ink-3">{STATUS[t.state]}</span>
    <Link className="min-w-0 flex-1 break-words hover:underline" to={`/task/${encodeURIComponent(t.id)}`}>{t.goal}</Link>
    {t.blockedSince && <><time className="text-xs text-ink-3" title={t.blockedSince}>{ago(t.blockedSince)}</time>
      <CancelBlocked task={{ ...t, blockedSince: t.blockedSince }} /></>}
  </li>)}</ul>;
}

/** Keep missing measurements and old node versions distinguishable from measured zeroes. */
function Machine({ d, tasks, schedules, children }: { d: DeviceCard; tasks: TaskNode[]; schedules: ScheduleItem[]; children?: React.ReactNode }) {
  const h = d.health;
  const hub = d.role === "hub";
  const browser = d.role === "interface";
  return <article className="space-y-4 rounded-lg border bg-raised p-5 shadow-soft">
    <header className="flex items-start justify-between gap-3">
      <div><h3 className="text-md font-medium">{d.name}</h3>
        <p className="text-xs text-ink-3">{[DEVICE_ROLE[d.role], d.kind && MACHINE_KIND[d.kind], ...d.paired.map(a => DEVICE_ADMISSION[a]), d.system, d.version && `NyPi ${d.version}`, d.relayed != null && (d.relayed ? "经中继" : "直连")].filter(Boolean).join(" · ")}</p>
      </div>
      <span className={d.connected ? "tag tag-accent" : "tag"}>{d.connected ? "在线" : browser ? "已配对" : "离线"}</span>
    </header>
    <div className="space-y-1 text-xs text-ink-2">
      {d.since && <p>{hub ? "Hub 启动" : d.connected ? "连接" : "记录更新"}于 {ago(d.since)} {hub && ` · PID ${d.hubPid}`}</p>}
      {d.heartbeat && <p title={d.heartbeat}>最后心跳 {ago(d.heartbeat)}</p>}
      {h && <p>{[h.loadOne != null && `1 分钟负载 ${h.loadOne.toFixed(2)}`, h.memoryBytes != null && `内存 ${formatBytes(h.memoryBytes)}`, h.availableMemory != null && `可用内存 ${formatBytes(h.availableMemory)}`, h.freeDisk != null && `磁盘可用 ${formatBytes(h.freeDisk)}`].filter(Boolean).join(" · ")}</p>}
      {d.policy && <p>审批 · {FLEET_APPROVAL[d.policy.approval]}　沙箱 · {d.policy.sandbox ? "自动" : "关闭"}</p>}
      {d.running > 0 && <p>{d.running} 项节点调用或连接</p>}
    </div>
    {!!d.harnesses.length && <section><h4 className="text-xs font-medium">编码 Agent</h4><ul className="divide-y">{d.harnesses.map(a => {
      const p = a.profile;
      return <li className="py-2 text-xs text-ink-2" key={a.name}>
        <strong className="text-sm text-ink">{a.name}</strong> · {p ? (p.installed ? "已安装" : "未安装") : (a.available ? "可启动" : "不可用")}
        {a.sessions != null && <span> · {a.sessions} 个会话</span>}
        {p && <><span> · {p.enabled ? "已启用" : "已关闭"}</span>
          <p>任务模型 {p.model ?? "由 Agent 选择"} · 思考强度 {p.thinking ? thinkingLabel(p.thinking) : "由 Agent 选择"}</p>
          <p>{p.unavailable && <strong>{HARNESS_UNAVAILABLE[p.unavailable]} · </strong>}{p.checkedAt ? `上次验证${p.passed ? "通过" : "失败"} · ${ago(p.checkedAt)} · ${p.signedIn == null ? "登录状态未知" : p.signedIn ? "当时已登录" : "需要登录"}` : "尚无验证记录，登录状态未知"}</p></>}
      </li>;
    })}</ul></section>}
    {children}
    {!!tasks.length && <section><h4 className="text-xs font-medium">任务</h4><Tasks tasks={tasks}/></section>}
    {!!schedules.length && <section><h4 className="text-xs font-medium">定时任务</h4><ul>{schedules.map(s => <li className="text-sm" key={s.id}>{s.text} {s.nextFire && <time className="text-xs text-ink-3">{new Date(s.nextFire).toLocaleString()}</time>}</li>)}</ul></section>}
    {!!d.tools.length && <details className="text-xs text-ink-3"><summary>设备工具（{d.tools.length}）</summary><p>{d.tools.join(" · ")}</p></details>}
  </article>;
}

export function Devices() {
  const now = useBoard(s => s.now);
  const overview = useApi<Overview>("/api/overview", 30_000);
  const schedules = useApi<SchedulesView>("/api/schedules", 30_000);
  if (!now) return <Skeleton lines={8}/>;
  return <Fleet now={now} overview={overview} schedules={schedules} />;
}

/** The fleet as drawn from the home screen and the two reads. */
export function Fleet({ now, overview, schedules }: { now: Now; overview: Loaded<Overview>; schedules: Loaded<SchedulesView> }) {
  const o = overview.data;
  const refreshing = overview.loading || schedules.loading;
  const p = now.planes.principal;
  const joins = now.inbox.filter((i): i is Extract<InboxItem, {kind:"join"}> => i.kind === "join");
  const alerts = now.inbox.filter((i): i is Extract<InboxItem, {kind:"alert"}> => i.kind === "alert");
  const tasks = now.graph.filter(t => !["done", "cancelled", "failed"].includes(t.state));
  const scheduled = (schedules.data?.schedules ?? []).filter(s => !s.finished);
  // Removed nodes and a stopped hub can still have ledger entries that need attention.
  const belongs = (d: DeviceCard, device?: string | null) =>
    d.role === "hub" ? !device || device === d.name : d.role === "node" && d.name === device;
  const withoutCard = (device?: string | null) => !now.devices.some(d => belongs(d, device));
  const unplaced = tasks.filter(t => withoutCard(t.place.device));
  const unplacedSchedules = scheduled.filter(s => withoutCard(s.device));
  return <div className="space-y-6">
    <div className="flex items-center justify-end">
      <Button size="sm" variant="quiet" disabled={refreshing} title="重新读取总览和定时任务" onClick={() => refreshFleet(overview, schedules)}>
        <RotateCw className={refreshing ? "h-3 w-3 animate-spin" : "h-3 w-3"} />
        {refreshing ? "刷新中" : "刷新"}
      </Button>
    </div>
    {overview.error && <ErrorNote error={overview.error} onRetry={overview.reload}/>}
    {schedules.error && <ErrorNote error={schedules.error} onRetry={schedules.reload}/>}
    {!!joins.length && <JoinRequests items={joins}/>}
    {!!alerts.length && <section><SectionTitle>当前警报</SectionTitle><AlertRows items={alerts} anchor={a => a.key} lit={null} onDismiss={key => act({action:"acknowledge",key})}/></section>}
    {o && <div className="grid gap-3 md:grid-cols-2">
      <Link to="/health?tab=economics" className="block rounded-lg border bg-raised p-5 transition-colors hover:bg-sunken/60 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent/40" aria-label={`今日 API 费用估算 ${cost(o.apiCostToday)}，查看开销与缓存`}>
        <h3 className="flex items-center justify-between text-xs text-ink-3">今日 API 费用估算<span className="text-2xs">开销与缓存 →</span></h3><p className="figure">{cost(o.apiCostToday)}</p>
        <p className="text-xs text-ink-2">{apiSpendWords(o)}</p></Link>
      <section className="rounded-lg border bg-raised p-5"><h3 className="text-xs text-ink-3">微信 ClawBot</h3><p className="mt-1 font-medium">{o.wechatBound ? "已绑定" : "未登录"}</p>
        <p className="text-xs text-ink-2">{o.wechatPush ? "可尝试主动推送" : "主动推送不可用"}{o.wechatLastInbound && ` · 最近来信 ${ago(o.wechatLastInbound)}`}</p>
        {!o.wechatBound && <p className="mt-1.5 text-xs text-ink-3">在 Hub 所在电脑运行 <code className="font-mono text-ink-2">nypi wechat-login</code> 并扫码绑定</p>}</section>
    </div>}
    <section><SectionTitle aside={now.devices.length}>设备</SectionTitle>
      {!now.devices.length && <Empty compact title="暂无设备报告"/>}
      <div className="grid items-start gap-4 lg:grid-cols-2">{now.devices.map(d => {
        const local = d.role === "hub";
        return <Machine key={`${d.role}:${d.name}`} d={d} tasks={tasks.filter(t => belongs(d, t.place.device))}
          schedules={scheduled.filter(s => belongs(d, s.device))}>
          {local && <section className="space-y-1 border-t pt-3 text-sm">
            <p>{p.live?.model ? "Principal 当前模型" : "Principal 默认模型"} · {p.live?.model || p.model || "模型未知"}</p>
            {p.active && <Link className="text-xs text-accent" to={`/activation/${encodeURIComponent(p.active.id)}`}>当前激活 {p.active.id}</Link>}
            {o && <><p>Chat · {now.planes.chat.live?.model || o.chatModel || "默认模型"}（API）</p>
              <p><Link className="hover:underline" to={modelCardHref("principal")} title="在设置中修改 Principal 的执行顺序">Principal 执行顺序 · {runnerOrderText(o.principalOrder)}</Link></p>
              <p><Link className="hover:underline" to={modelCardHref("work")} title="在设置中修改 Worker 的执行顺序">Worker 执行顺序 · {runnerOrderText(o.workerOrder)}</Link></p></>}
            {now.processes.map(process => <p className="text-xs text-ink-2" key={process.id}>{process.frontEnd} · PID {process.pid} · {stepWords(process.step)} {process.task?.goal}</p>)}
          </section>}
        </Machine>;
      })}</div>
    </section>
    {(unplaced.length > 0 || unplacedSchedules.length > 0) && <section>
      <SectionTitle>尚无设备报告的工作</SectionTitle>
      <Tasks tasks={unplaced}/>
      {unplacedSchedules.map(s => <p key={s.id} className="text-sm">{s.device || "Hub"} · {s.text}</p>)}
    </section>}
  </div>;
}
