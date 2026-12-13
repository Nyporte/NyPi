// The fleet, with the hub's processes and each task at its reported destination.
import { Link } from "react-router-dom";
import { act } from "@/api/client";
import type { DeviceCard, InboxItem, Overview, ScheduleItem, SchedulesView, TaskNode } from "@/api/types";
import { JoinRequests, AlertRows } from "@/components/needs/Needs";
import { Empty, ErrorNote, SectionTitle, Skeleton } from "@/components/ui";
import { ago, cost } from "@/lib/format";
import { formatBytes } from "@/lib/userAttachments";
import { useApi } from "@/lib/useApi";
import { HARNESS_UNAVAILABLE, DEVICE_ADMISSION, MACHINE_KIND, DEVICE_ROLE, FLEET_APPROVAL, PLANE, STATUS, runnerOrderText, stepWords } from "@/lib/words";
import { useBoard } from "@/store";

/** A cancellation names the exact blocked record that was drawn. */
function Tasks({ tasks }: { tasks: TaskNode[] }) {
  return <ul className="divide-y">{tasks.map(t => <li key={t.id} className="flex items-baseline gap-2 py-1.5 text-sm">
    <span className="shrink-0 text-xs text-ink-3">{STATUS[t.state]}</span>
    <Link className="min-w-0 flex-1 break-words hover:underline" to={`/task/${encodeURIComponent(t.id)}`}>{t.goal}</Link>
    {t.blockedSince && <><time className="text-xs text-ink-3" title={t.blockedSince}>{ago(t.blockedSince)}</time>
      <button className="text-xs text-accent" onClick={() => void act({ action: "cancelBlocked", task: t.id, since: t.blockedSince! }, { done: "已取消任务" })}>取消任务</button></>}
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
          <p>任务模型 {p.model ?? "由 Agent 选择"} · 思考强度 {p.thinking ?? "由 Agent 选择"}</p>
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
  const o = overview.data;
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
    {overview.error && <ErrorNote error={overview.error} onRetry={overview.reload}/>}
    {schedules.error && <ErrorNote error={schedules.error} onRetry={schedules.reload}/>}
    {!!joins.length && <JoinRequests items={joins}/>}
    {!!alerts.length && <section><SectionTitle>当前警报</SectionTitle><AlertRows items={alerts} anchor={a => a.key} lit={null} onDismiss={key => act({action:"acknowledge",key})}/></section>}
    {o && <div className="grid gap-3 md:grid-cols-2">
      <section className="rounded-lg border bg-raised p-5"><h3 className="text-xs text-ink-3">今日 API 费用估算</h3><p className="figure">{cost(o.apiCostToday)}</p>
        <p className="text-xs text-ink-2">今日有 API 调用的平面 · {o.apiPlanesToday.map(x => PLANE[x]).join("、") || "暂无记录"}</p></section>
      <section className="rounded-lg border bg-raised p-5"><h3 className="text-xs text-ink-3">微信 ClawBot</h3><p className="mt-1 font-medium">{o.wechatBound ? "已绑定" : "未登录"}</p>
        <p className="text-xs text-ink-2">{o.wechatPush ? "可尝试主动推送" : "主动推送不可用"}{o.wechatLastInbound && ` · 最近来信 ${ago(o.wechatLastInbound)}`}</p></section>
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
              <p>Principal 执行顺序 · {runnerOrderText(o.principalOrder)}</p>
              <p>Worker 执行顺序 · {runnerOrderText(o.workerOrder)}</p></>}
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
