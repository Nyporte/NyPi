// The board owns routing. The same editor orders the executors of either plane and shows the
// models and thinking levels advertised by the hub device on this visit, keeping saved choices
// through outages. Every row sets its own level (decision D219): a harness's through
// `setRunnerThinking`, native's through its plane's slot.
import clsx from "clsx";
import { ArrowDown, ArrowUp, X } from "lucide-react";
import { useEffect, useState } from "react";
import { act } from "@/api/client";
import type { Action, HarnessHealth, ModelChoice, ModelSetting, RunnerCatalog, RunnerRole, RunnerSettings } from "@/api/types";
import { byProvider, modelLabel, offered } from "@/lib/models";
import { modelCardId } from "@/lib/routes";
import type { Loaded } from "@/lib/useApi";
import { HARNESS_UNAVAILABLE, SLOT } from "@/lib/words";

interface Props {
  role: RunnerRole;
  setting: ModelSetting;
  config: RunnerSettings;
  harnesses: HarnessHealth[];
  probe: Loaded<RunnerCatalog>;
  catalog: ModelChoice[];
  levels: string[];
  all: boolean;
  loading: boolean;
  reload: () => void;
  lit: boolean;
}

const label = (name: string) => name === "native" ? "NyPi 内置循环" : name;

interface HarnessModelProps {
  name: string;
  chosen: string;
  models: string[];
  manual: boolean;
  busy: boolean;
  probing: boolean;
  save: (id: string) => Promise<boolean>;
}

/** A fresh catalog may arrive while the user is typing an offline harness's model ID. */
function HarnessModel({ name, chosen, models, manual, busy, probing, save }: HarnessModelProps) {
  const [draft, setDraft] = useState<string | null>(null);
  // A save from another window can also confirm this draft.
  useEffect(() => setDraft((text) => text === chosen ? null : text), [chosen]);
  if (!manual && draft === null) {
    return <label className="min-w-[160px] flex-[2]">
      <span className="text-2xs text-ink-3">模型</span>
      <select aria-label={name} className="field mt-1 text-sm" value={chosen} disabled={busy || probing}
        onChange={(event) => void save(event.target.value)}>
        <option value="">执行器默认模型</option>
        {chosen && !models.includes(chosen) && <option value={chosen}>{chosen}（已配置）</option>}
        {models.map((id) => <option key={id} value={id}>{id}</option>)}
      </select>
    </label>;
  }
  const text = draft ?? chosen;
  return <form className="flex min-w-[180px] flex-[2] items-end gap-2" onSubmit={async (event) => {
    event.preventDefault();
    if (!busy && text.trim() !== chosen && await save(text.trim())) setDraft(null);
  }}>
    <label className="flex-1 text-2xs text-ink-3">模型 ID
      <input aria-label={name} className="field mt-1 text-sm" value={text} maxLength={512} disabled={busy}
        onChange={(event) => setDraft(event.target.value === chosen ? null : event.target.value)} placeholder="留空使用执行器默认模型" />
    </label>
    <button type="submit" className="chip" disabled={busy || text.trim() === chosen}>保存</button>
  </form>;
}

interface ThinkingProps {
  name: string;
  chosen: string;
  levels: string[];
  /** The words for clearing the row's own level; null where the row always has one. */
  clear: string | null;
  /** The level the chosen model's id carries, which stands over this choice. */
  pinned?: string;
  busy: boolean;
  save: (level: string | null) => void;
}

/** One executor's thinking level, beside its model. */
function Thinking({ name, chosen, levels, clear, pinned, busy, save }: ThinkingProps) {
  return <label className="min-w-[130px] flex-1">
    <span className="text-2xs text-ink-3">思考强度</span>
    <select aria-label={name} className="field mt-1 text-sm" value={chosen} disabled={busy}
      onChange={(event) => save(event.target.value || null)}>
      {clear !== null ? <option value="">{clear}</option> : !chosen && <option value="" disabled>默认</option>}
      {chosen && !levels.includes(chosen) && <option value={chosen}>{chosen}（已配置）</option>}
      {levels.map((level) => <option key={level} value={level}>{level}</option>)}
    </select>
    {pinned && <p className="mt-1 text-xs text-ink-3">模型 ID 已固定 {pinned}，此项暂不生效</p>}
  </label>;
}

export function RunnerCard({ role, setting, config, harnesses, probe, catalog, levels, all, loading, reload, lit }: Props) {
  const [saving, setSaving] = useState(false);
  const { order } = config;
  const available = ["native", ...Object.keys(config.models)].filter((name) => !order.includes(name));
  const busy = saving || loading;
  async function save(action: Action) {
    setSaving(true);
    try {
      const result = await act(action);
      // A stale page must show the saved order before the user chooses again.
      if (result.ok || result.outcome.code === "runnerOrderChanged") reload();
      return result.ok;
    } finally {
      setSaving(false);
    }
  }
  const setOrder = (next: string[]) => save({ action: "setRunnerOrder", role, expectedOrder: order, order: next });
  // Moving one row never changes the membership of the policy.
  function move(index: number, by: number) {
    const next = [...order];
    [next[index], next[index + by]] = [next[index + by], next[index]];
    void setOrder(next);
  }
  return <article id={modelCardId(setting.slot)} className={clsx("scroll-mt-6 rounded-lg border bg-raised p-5 shadow-soft md:col-span-2", lit && "ring-2 ring-accent/40")} aria-busy={busy}>
    <div className="flex flex-wrap items-baseline justify-between gap-2">
      <h3 className="h-card">{SLOT[setting.slot].title}</h3>
      <span className="text-xs text-ink-3">{role === "worker" ? "下一个任务生效" : "下一次激活生效"}</span>
    </div>
    <p className="mt-1.5 text-sm text-ink-2">执行器无法启动或账号暂时不可用时，按顺序尝试下一个执行器。可能已经执行的操作不会重试。 移出列表即可停用。</p>
    <ol className="my-4 divide-y rounded-md border px-3">
      {order.map((name, index) => {
        const native = name === "native";
        const discovery = probe.data?.agents[name];
        const chosen = (native ? setting.model : config.models[name]) ?? "";
        const models = discovery?.state === "ready" ? discovery.models : [];
        const checked = harnesses.find((h) => h.name === name)?.check?.unavailable;
        // A new request can still be in flight while the last successful catalog stays visible.
        const fresh = !probe.loading && !probe.error ? discovery : undefined;
        const account = fresh?.state === "ready" ? fresh.account : null;
        const refusal = fresh?.state === "unavailable" ? fresh.unavailable : account?.unavailable;
        const fieldName = `${label(name)} 模型`;
        const thinkingName = `${label(name)} 思考强度`;
        // Offline, NyPi's own levels: the session sets the nearest one the harness offers.
        const offeredLevels = discovery?.state === "ready" && discovery.levels.length ? discovery.levels : levels;
        const pinned = discovery?.state === "ready" && chosen ? discovery.pinned[chosen] : undefined;
        const planeLevel = setting.thinking ? `与内置循环相同（${setting.thinking}）` : "与内置循环相同";
        const nativeModel = native && chosen ? catalog.find((model) => model.reference === chosen) : undefined;
        const status = native ? (nativeModel ? (nativeModel.ready ? "直连 API · 已配置密钥" : "直连 API · 缺少密钥") : "直连模型 API") : probe.loading ? "正在探测…" : probe.error ? "探测失败" :
          refusal ? HARNESS_UNAVAILABLE[refusal] : fresh?.state === "ready" ? `已连接 · ${models.length} 个模型` : "无法连接";
        const detail = native ? null : probe.error ?? (fresh?.state === "unavailable" ? fresh.detail : null);
        return <li key={name} className="flex flex-wrap items-center gap-3 py-3">
          <div className="min-w-[115px] flex-1">
            <strong className="text-sm">{label(name)}</strong>
            <p className="text-xs text-ink-3" role="status">{status}</p>
            {account?.signedIn && !refusal && <p className="text-xs text-ink-3">已登录</p>}
            {account && (account.primaryUsedPercent != null || account.secondaryUsedPercent != null) &&
              <p className="text-xs text-ink-2">{[
                account.primaryUsedPercent != null && `主窗口已用 ${account.primaryUsedPercent}%`,
                account.secondaryUsedPercent != null && `次窗口已用 ${account.secondaryUsedPercent}%`,
              ].filter(Boolean).join(" · ")}</p>}
            {!native && checked && checked !== refusal && <p className="text-xs text-ink-3">最近运行或自检 · {HARNESS_UNAVAILABLE[checked]}</p>}
            {detail && <p className="break-words text-xs text-warn" lang="en">{detail}</p>}
          </div>
          {native ? <label className="min-w-[160px] flex-[2]">
            <span className="text-2xs text-ink-3">模型</span>
            <select aria-label={fieldName} className="field mt-1 text-sm" value={chosen} disabled={busy}
              onChange={(event) => void save({ action: "setModel", key: setting.key, model: event.target.value || null })}>
              <option value="" disabled={!setting.fallback}>{setting.fallback ? "与 Worker 相同" : "选择模型"}</option>
              {byProvider(offered(catalog, all, chosen)).map(([provider, choices]) => <optgroup key={provider} label={provider}>
                {choices.map((m) => <option key={m.reference} value={m.reference}>{modelLabel(m)}</option>)}
              </optgroup>)}
            </select>
          </label> : <HarnessModel name={fieldName} chosen={chosen} models={models} busy={busy} probing={probe.loading}
            manual={(!probe.loading || !!probe.data || !!probe.error) && (!!probe.error || !models.length)}
            save={(id) => save({ action: "setRunnerModel", role, runner: name, model: id || null })} />}
          {native ? setting.thinkingKey && <Thinking name={thinkingName} chosen={setting.thinking ?? ""} levels={levels}
            clear={null} busy={busy} save={(level) => { if (level) void save({ action: "setThinking", key: setting.thinkingKey!, level }); }} />
            : <Thinking name={thinkingName} chosen={config.thinking[name] ?? ""} levels={offeredLevels} pinned={pinned}
              clear={role === "principal" ? planeLevel : "执行器默认"} busy={busy}
              save={(level) => void save({ action: "setRunnerThinking", role, runner: name, level })} />}
          <div className="flex gap-1">
            <button type="button" className="chip" aria-label={`上移 ${label(name)}`} disabled={busy || !index} onClick={() => move(index, -1)}><ArrowUp size={15} /></button>
            <button type="button" className="chip" aria-label={`下移 ${label(name)}`} disabled={busy || index === order.length - 1} onClick={() => move(index, 1)}><ArrowDown size={15} /></button>
            <button type="button" className="chip" aria-label={`停用 ${label(name)}`} disabled={busy || order.length < 2} onClick={() => void setOrder(order.filter((item) => item !== name))}><X size={15} /></button>
          </div>
        </li>;
      })}
    </ol>
    <div className="flex flex-wrap items-center gap-4">
      {available.length > 0 && <label className="text-xs text-ink-2">添加执行器
        <select className="field mt-1 text-sm" value="" disabled={busy} onChange={(event) => void setOrder([...order, event.target.value])}>
          <option value="" disabled>选择执行器</option>
          {available.map((name) => <option key={name} value={name} disabled={harnesses.some((h) => h.name === name && h.readiness === "disabled")}>{label(name)}</option>)}
        </select>
      </label>}
      <button type="button" className="chip" onClick={probe.reload} disabled={probe.loading}>重新探测</button>
    </div>
  </article>;
}
