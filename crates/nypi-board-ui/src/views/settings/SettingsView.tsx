// Settings (`/settings`, decision D106): the model and thinking level each part of Lucia runs on,
// the executor orders and per-harness models (D170), the specialists Lucia can hand
// work to (read only), and every prompt she reads, editable with ⌘S, the built-in text one click
// away, and Restore default asked twice. A prompt's description is shown in a short Chinese line where
// the page has one for it, else in the prompt book's English. The board sends each card as facts (its slot, what runs
// without a model of its own, from when a choice applies) and the page words them (decision D148,
// lib/words.ts); a card is opened on by its address (`#model-chat`). An unsaved
// draft is never overwritten by the board's own text and is not left behind without asking:
// closing or reloading the page asks (beforeunload), and so does following a link inside the
// board (the app uses a `BrowserRouter`, which has no navigation blocker; the browser's own Back
// button is not asked about).
import { HARNESS_READINESS, HARNESS_UNAVAILABLE } from "@/lib/words";
import clsx from "clsx";
import { ChevronRight, RotateCcw } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useLocation } from "react-router-dom";
import { act } from "@/api/client";
import type { ModelChoice, ModelSetting, RunnerCatalog, PromptSetting, SettingsView as SettingsData } from "@/api/types";
import { useApi } from "@/lib/useApi";
import { byProvider, modelLabel, offered } from "@/lib/models";
import { RunnerCard } from "./RunnerCard";
import { modelCardId } from "@/lib/routes";
import { APPLIES_FROM, SLOT, promptReadsWords, sameAs, thinkingLabel } from "@/lib/words";
import { Reveal } from "@/components/detail/parts";
import { Button, CopyButton, ErrorNote, PageHead, SectionTitle, Skeleton, TwoStepButton } from "@/components/ui";
import { Specialists } from "./Specialists";
import { AutonomySection } from "./Autonomy";

/** The chip that says what a card's part runs on now. */
const NOW = "mt-1 max-w-[50%] truncate rounded-sm bg-ink/[0.05] px-1.5 py-0.5 text-2xs";

/** A native model slot with its thinking level and inheritance. Deep links highlight its card. */
export function ModelSlot({ setting, catalog, levels, all, reload, lit }: { setting: ModelSetting; catalog: ModelChoice[]; levels: string[]; all: boolean; reload: () => void; lit?: boolean }) {
  const [busy, setBusy] = useState(false);
  const words = SLOT[setting.slot];
  const chosen = setting.model ?? null;
  const groups = byProvider(offered(catalog, all, chosen));
  const inherits = setting.fallback ? sameAs(setting.fallback) : null;
  // What it runs on now: a name (a runner, a model) as code, or the page's words for having none.
  const named = chosen;
  const now = named ?? inherits ?? "未选择";
  const choose = async (value: string) => {
    setBusy(true);
    // From when it applies is the slot's own fact: a turn, a lookup, an activation, a task.
    await act({ action: "setModel", key: setting.key, model: value || null }, { done: `已保存：${APPLIES_FROM[setting.appliesFrom]}` });
    setBusy(false);
    reload();
  };
  const think = async (level: string) => {
    if (!setting.thinkingKey) return;
    setBusy(true);
    await act({ action: "setThinking", key: setting.thinkingKey, level }, { done: "已保存" });
    setBusy(false);
    reload();
  };
  return (
    <article
      id={modelCardId(setting.slot)}
      className={clsx("flex scroll-mt-6 flex-col rounded-lg border bg-raised p-5 shadow-soft transition-opacity", busy && "opacity-70", lit && "ring-2 ring-accent/40")}
      aria-busy={busy || undefined}
    >
      <div className="flex items-start justify-between gap-3">
        <h3 className="h-card">{words.title}</h3>
        {named ? (
          <code className={clsx(NOW, "text-ink-2")} title={`当前：${now}`}>
            {now}
          </code>
        ) : (
          <span className={clsx(NOW, "text-ink-3")} title={`当前：${now}`}>
            {now}
          </span>
        )}
      </div>
      <p className="mt-1.5 text-sm text-ink-2">{words.about}</p>
      <div className="mt-auto flex flex-wrap gap-3 pt-4">
        <label className="min-w-[200px] flex-[3]">
          <span className="text-2xs font-medium text-ink-3">模型</span>
          <select className="field mt-1 text-sm touch:text-base" value={chosen ?? ""} disabled={busy} onChange={(e) => choose(e.target.value)}>
            {inherits ? <option value="">{inherits}</option> : !chosen && <option value="" disabled>选择模型</option>}
            {groups.map(([provider, models]) => (
              <optgroup key={provider} label={provider}>
                {models.map((m) => (
                  <option key={m.reference} value={m.reference}>
                    {modelLabel(m)}
                  </option>
                ))}
              </optgroup>
            ))}
          </select>
        </label>
        {setting.thinkingKey && (
          <label className="min-w-[120px] flex-1">
            <span className="text-2xs font-medium text-ink-3">
              思考强度
              {/* Set here, or the part's default: said beside the label, so it is seen at a glance. */}
              <span className={clsx("ml-1.5 rounded-sm px-1 font-normal", setting.thinking ? "bg-accent/10 text-accent" : "bg-ink/[0.05] text-ink-3")}>
                {setting.thinking ? "单独设定" : "默认继承"}
              </span>
            </span>
            <select className="field mt-1 text-sm touch:text-base" value={setting.thinking ?? ""} disabled={busy} onChange={(e) => e.target.value && think(e.target.value)}>
              {/* Unset, the part thinks at its default; the board cannot set it back to unset. The
                  levels are worded here and sent as their identifiers. */}
              {!setting.thinking && <option value="">默认</option>}
              {setting.thinking && !levels.includes(setting.thinking) && <option value={setting.thinking}>{thinkingLabel(setting.thinking)}（已配置）</option>}
              {levels.map((l) => (
                <option key={l} value={l}>
                  {thinkingLabel(l)}
                </option>
              ))}
            </select>
          </label>
        )}
      </div>
    </article>
  );
}

export function Prompt({ prompt, open, onToggle, reload, onDirty }: { prompt: PromptSetting; open: boolean; onToggle: () => void; reload: () => void; onDirty: (name: string, dirty: boolean) => void }) {
  const [draft, setDraft] = useState(prompt.text);
  const [busy, setBusy] = useState(false);
  const [builtin, setBuiltin] = useState(false);
  // The board's text the draft began from: a new one replaces the draft only when the draft is
  // still that text, so an edit in progress is never overwritten.
  const base = useRef(prompt.text);
  useEffect(() => {
    setDraft((d) => (d === base.current ? prompt.text : d));
    base.current = prompt.text;
  }, [prompt.text]);
  const changed = draft !== prompt.text;
  useEffect(() => onDirty(prompt.name, changed), [prompt.name, changed, onDirty]);
  useEffect(() => () => onDirty(prompt.name, false), [prompt.name, onDirty]);
  const ph = prompt.placeholders ?? [];
  const empty = !draft.trim();
  const missing = ph.filter((p) => !draft.includes(p));
  const savable = changed && !empty && missing.length === 0;
  const save = async () => {
    if (!savable || busy) return;
    setBusy(true);
    await act({ action: "savePrompt", name: prompt.name, text: draft }, { done: "已保存：下次读取时生效" });
    setBusy(false);
    reload();
  };
  const rows = Math.min(28, Math.max(8, draft.split("\n").length + 1));
  // Who reads it and when: the page's own line where it has one, else the prompt book's English.
  const readsWords = promptReadsWords(prompt.reads);
  const reads = readsWords ?? prompt.reads;
  const readsLang = readsWords ? undefined : "en";
  return (
    <li className={clsx("rounded-lg border bg-raised transition-shadow", open && "shadow-lift")}>
      <button type="button" className="flex w-full items-center gap-3 px-5 py-3.5 text-left" onClick={onToggle} aria-expanded={open}>
        <ChevronRight className={clsx("h-4 w-4 shrink-0 text-ink-3 transition-transform duration-200", open && "rotate-90")} />
        {/* A prompt is its file: named by it, as `~/.nypi/prompt/<name>.md` and the docs name it. */}
        <span className="shrink-0 font-mono text-sm font-medium text-ink">{prompt.name}.md</span>
        {prompt.edited && <span className="tag tag-accent">已修改</span>}
        {changed && <span className="tag tag-warn">未保存</span>}
        <span className="flex-1" />
        {!open && (
          <span className="hidden min-w-0 truncate text-xs text-ink-3 md:block" lang={readsLang} title={readsWords ? prompt.reads : undefined}>
            {reads}
          </span>
        )}
      </button>
      <Reveal open={open}>
        <div className="border-t px-5 pb-5 pt-4">
          {/* What reads it and when: a line of its own, whole. */}
          <p className="text-xs text-ink-3" lang={readsLang} title={readsWords ? prompt.reads : undefined}>
            {reads}
          </p>
          <p className="mb-3 mt-1 text-xs text-ink-3">
            {ph.length > 0 ? (
              <>
                使用时填入 <span className="font-mono text-ink-2">{ph.join(" ")}</span>
              </>
            ) : (
              "没有需要填入的占位符"
            )}
          </p>
          <div className={clsx("grid gap-3", builtin && "lg:grid-cols-2")}>
            <textarea
              value={draft}
              rows={rows}
              spellCheck={false}
              aria-label={`提示词 ${prompt.name}`}
              readOnly={busy}
              aria-busy={busy || undefined}
              aria-invalid={changed && (empty || missing.length > 0) ? true : undefined}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
                  e.preventDefault();
                  void save();
                }
              }}
              className="code-surface w-full resize-y px-4 py-3 text-xs leading-[1.65] text-ink outline-none focus:border-accent/40 focus:shadow-[0_0_0_3px_rgb(var(--accent)/0.1)]"
            />
            {builtin && (
              <div className="code-surface max-h-[640px] overflow-auto whitespace-pre-wrap bg-sunken/60 px-4 py-3 text-xs leading-[1.65] text-ink-2">
                <p className="mb-2 font-sans text-2xs font-medium text-ink-3">内置文本</p>
                {prompt.builtin}
              </div>
            )}
          </div>
          {changed && (empty || missing.length > 0) && (
            <p className="mt-2 flex items-center gap-2 text-xs text-warn" role="status">
              <span className="dot shrink-0 bg-warn" />
              {empty
                ? "提示词不能为空。"
                : `缺少 ${missing.join("、")}：需保留在文本中才能填入。`}
            </p>
          )}
          <div className="mt-3 flex flex-wrap items-center gap-2">
            <Button size="sm" variant="primary" onClick={save} disabled={!savable || busy}>
              保存
            </Button>
            <Button size="sm" onClick={() => setDraft(prompt.text)} disabled={!changed || busy}>
              撤销修改
            </Button>
            <Button size="sm" variant="quiet" onClick={() => setBuiltin((b) => !b)} aria-pressed={builtin}>
              {builtin ? "隐藏内置文本" : "显示内置文本"}
            </Button>
            <CopyButton text={draft} />
            <span className="hidden text-2xs text-ink-3 md:inline">
              <span className="kbd">⌘S</span> 保存
            </span>
            <span className="flex-1" />
            {prompt.edited && (
              <TwoStepButton size="sm" icon={<RotateCcw className="h-3 w-3" />} armedLabel="确认恢复默认？" disabled={busy} onConfirm={async () => {
                setBusy(true);
                await act({ action: "resetPrompt", name: prompt.name }, { done: "已恢复内置文本" });
                setBusy(false);
                reload();
              }}>
                恢复默认
              </TwoStepButton>
            )}
          </div>
        </div>
      </Reveal>
    </li>
  );
}

/** The latest explicit check is dated so a previous success cannot imply current sign-in. */
export function Harnesses({ harnesses }: { harnesses: import("@/api/types").HarnessHealth[] }) {
  return <section className="mt-12"><SectionTitle>本机编码 Agent</SectionTitle>
    <ul className="divide-y rounded-lg border bg-raised px-5">{harnesses.map(h => <li key={h.name} className="py-3">
      <strong>{h.name}</strong> · {h.check?.unavailable ? HARNESS_UNAVAILABLE[h.check.unavailable] : HARNESS_READINESS[h.readiness]} · <code>{h.binary}</code>
      <p className="text-xs text-ink-2">{h.check ? `最近检查${h.check.passed ? "通过" : "失败"} · ${h.check.at}` : "尚未检查"} · <code>nypi acp check {h.name}</code></p>
    </li>)}</ul></section>;
}

export function SettingsView() {
  const { data, error, reload, loading } = useApi<SettingsData>("/api/settings");
  // One fresh discovery shared by both cards on every visit. Saving a choice only refreshes settings.
  const probe = useApi<RunnerCatalog>("/api/settings/runners");
  const reloadProbe = probe.reload;
  // Returning to an open settings tab is another visit. Both cards share one discovery.
  useEffect(() => {
    const onVisible = () => {
      if (!document.hidden) {
        reload();
        reloadProbe();
      }
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, [reload, reloadProbe]);
  const [all, setAll] = useState(false);
  const [open, setOpen] = useState<string | null>(null);
  const keyed = useMemo(() => data?.catalog.filter((m) => m.ready).length ?? 0, [data]);
  const [dirty, setDirty] = useState<ReadonlySet<string>>(() => new Set());
  const onDirty = useCallback((name: string, on: boolean) => {
    setDirty((d) => {
      if (d.has(name) === on) return d;
      const next = new Set(d);
      if (on) next.add(name);
      else next.delete(name);
      return next;
    });
  }, []);
  useLeaveGuard(dirty.size > 0);
  // The card the address names (`/settings#model-chat`): brought into view once the cards are drawn.
  const { hash } = useLocation();
  const named = hash.slice(1);
  const drawn = !!data;
  useEffect(() => {
    if (drawn && named) document.getElementById(named)?.scrollIntoView({ block: "center" });
  }, [drawn, named]);
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <PageHead title="设置" lede="Lucia 各部分使用的模型和提示词。修改从下一轮对话、下一次激活或下一个任务起生效；进行中的工作按原设置完成。" />
      <div className="max-w-[1100px] px-6 pb-20 pt-6 md:px-10">
        {!data ? (
          error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={8} />
        ) : (
          <>
            {error && (
              <div className="mb-4">
                <ErrorNote stale error={error} onRetry={reload} />
              </div>
            )}
            <section>
              <SectionTitle
                aside={
                  <span className="flex items-center gap-3">
                    <span className="num">
                      {keyed}/{data.catalog.length} 个模型已配置密钥
                    </span>
                    <button type="button" className="chip chip-sm" data-on={all} aria-pressed={all} onClick={() => setAll(!all)}>
                      显示全部
                    </button>
                  </span>
                }
              >
                模型
              </SectionTitle>
              <div className="grid gap-3 md:grid-cols-2">
                {data.models.map((m) => m.slot === "principal" || m.slot === "work" ? (
                  <RunnerCard key={m.key} role={m.slot === "work" ? "worker" : "principal"}
                    setting={m} config={m.slot === "work" ? data.worker : data.principal}
                    harnesses={data.harnesses} probe={probe} catalog={data.catalog} levels={data.levels}
                    all={all} loading={loading} reload={reload} lit={named === modelCardId(m.slot)} />
                ) : (
                  <ModelSlot key={m.key} setting={m} catalog={data.catalog} levels={data.levels}
                    all={all} reload={reload} lit={named === modelCardId(m.slot)} />
                ))}
              </div>
            </section>
            <Harnesses harnesses={data.harnesses} />
            <AutonomySection className="mt-12" review={data.globalReview} reload={reload} />
            <Specialists className="mt-12" />
            <section className="mt-12">
              <SectionTitle aside={dirty.size > 0 ? <span className="text-warn">{dirty.size} 个未保存</span> : null}>提示词</SectionTitle>
              <p className="-mt-1.5 mb-4 text-xs text-ink-3">每个提示词在使用时读取，修改在下次读取时生效。</p>
              <ul className="space-y-2">
                {data.prompts.map((p) => (
                  <Prompt key={p.name} prompt={p} open={open === p.name} onToggle={() => setOpen(open === p.name ? null : p.name)} reload={reload} onDirty={onDirty} />
                ))}
              </ul>
            </section>
          </>
        )}
      </div>
    </div>
  );
}

/** While a draft is unsaved: closing or reloading the page asks, and so does a link inside the
 * board (a capture listener on the document sees the click before the router does). */
function useLeaveGuard(on: boolean) {
  useEffect(() => {
    if (!on) return;
    const unload = (e: BeforeUnloadEvent) => {
      e.preventDefault();
      e.returnValue = "";
    };
    const click = (e: MouseEvent) => {
      if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
      const a = (e.target as Element | null)?.closest?.("a[href]") as HTMLAnchorElement | null;
      if (!a || a.target === "_blank" || a.origin !== window.location.origin || a.pathname === window.location.pathname) return;
      if (!window.confirm("有提示词修改尚未保存。确定不保存就离开？")) {
        e.preventDefault();
        e.stopPropagation();
      }
    };
    window.addEventListener("beforeunload", unload);
    document.addEventListener("click", click, true);
    return () => {
      window.removeEventListener("beforeunload", unload);
      document.removeEventListener("click", click, true);
    };
  }, [on]);
}
