// Autonomous progression settings (`dmn`, `goals`, `autopilot`, decision D142): hot-reloaded on
// the hub's scheduler and the Principal's runner without restart. Every card validates inputs
// client-side (mirrored server-side in nypi-board/src/settings.rs), shows instant save feedback,
// and reports unsaved drafts into SettingsView's leave guard. Zero inline `style=` attributes
// (strict board CSP).
import clsx from "clsx";
import { useEffect, useRef, useState } from "react";
import { act } from "@/api/client";
import type { AutopilotSetting, DmnSetting, GoalsSetting } from "@/api/types";
import { Button, SectionTitle } from "@/components/ui";

/** Pure client-side validation for DMN settings; returns a zh-CN reason or null when valid. */
export function validateDmn(d: DmnSetting): string | null {
  if (!Number.isInteger(d.idleMinutes) || d.idleMinutes < 1 || d.idleMinutes > 10_080) {
    return "空闲阈值需为 1–10080 之间的整数分钟。";
  }
  if (!Number.isInteger(d.minIntervalMinutes) || d.minIntervalMinutes < 1 || d.minIntervalMinutes > 10_080) {
    return "最小间隔需为 1–10080 之间的整数分钟。";
  }
  if (!Number.isFinite(d.everyHours) || d.everyHours < 0 || d.everyHours > 720) {
    return "保底巡视周期需在 0–720 小时之间（0 表示关闭）。";
  }
  if (!Number.isInteger(d.maxPassesPerDay) || d.maxPassesPerDay < 1 || d.maxPassesPerDay > 500) {
    return "每日最多轮次需为 1–500 之间的整数。";
  }
  if (!Number.isInteger(d.maxTokensPerDay) || d.maxTokensPerDay < 1_000 || d.maxTokensPerDay > 100_000_000) {
    return "每日 Token 上限需为 1,000–100,000,000 之间的整数。";
  }
  return null;
}

/** Pure client-side validation for GoalReview settings; returns a zh-CN reason or null when valid. */
export function validateGoals(g: GoalsSetting): string | null {
  if (!Number.isFinite(g.reviewEveryHours) || g.reviewEveryHours < 0 || g.reviewEveryHours > 720) {
    return "目标巡检周期需在 0–720 小时之间（0 表示关闭）。";
  }
  if (!Number.isInteger(g.maxReviewsPerDay) || g.maxReviewsPerDay < 1 || g.maxReviewsPerDay > 500) {
    return "每日最多巡检次数需为 1–500 之间的整数。";
  }
  if (!Number.isInteger(g.maxTokensPerDay) || g.maxTokensPerDay < 1_000 || g.maxTokensPerDay > 100_000_000) {
    return "目标巡检每日 Token 上限需为 1,000–100,000,000 之间的整数。";
  }
  return null;
}

/** Pure client-side validation for Autopilot settings; returns a zh-CN reason or null when valid. */
export function validateAutopilot(a: AutopilotSetting): string | null {
  if (!Number.isInteger(a.cooldownSecs) || a.cooldownSecs < 5 || a.cooldownSecs > 86_400) {
    return "冷却时间需为 5–86400 之间的整数秒。";
  }
  if (!Number.isInteger(a.maxConsecutivePasses) || a.maxConsecutivePasses < 1 || a.maxConsecutivePasses > 200) {
    return "最大连续轮次需为 1–200 之间的整数。";
  }
  if (!Number.isInteger(a.maxConsecutiveNoops) || a.maxConsecutiveNoops < 1 || a.maxConsecutiveNoops > 50) {
    return "连续无推进/报错熔断阈值需为 1–50 之间的整数。";
  }
  if (!Number.isInteger(a.maxTokensPerDay) || a.maxTokensPerDay < 1_000 || a.maxTokensPerDay > 100_000_000) {
    return "Autopilot 每日 Token 上限需为 1,000–100,000,000 之间的整数。";
  }
  return null;
}

function sameJson(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/** Parse a non-negative numeric text input; returns NaN for empty or invalid text so validation flags it. */
function parseNum(raw: string, float = false): number {
  const trimmed = raw.trim();
  if (!trimmed) return Number.NaN;
  return float ? Number.parseFloat(trimmed) : Number(trimmed);
}

function NumberField({
  label,
  hint,
  value,
  min,
  max,
  step = 1,
  disabled,
  onChange,
}: {
  label: string;
  hint?: string;
  value: number;
  min: number;
  max: number;
  step?: number;
  disabled: boolean;
  onChange: (next: number) => void;
}) {
  return (
    <label className="block">
      <span className="text-2xs font-medium text-ink-3">{label}</span>
      <input
        type="number"
        className="field num mt-1 text-sm touch:text-base"
        value={Number.isFinite(value) ? value : ""}
        min={min}
        max={max}
        step={step}
        disabled={disabled}
        onChange={(e) => onChange(parseNum(e.target.value, step < 1))}
      />
      {hint && <span className="mt-1 block text-2xs text-ink-3">{hint}</span>}
    </label>
  );
}

function CardFooter({
  changed,
  busy,
  error,
  onSave,
  onReset,
}: {
  changed: boolean;
  busy: boolean;
  error: string | null;
  onSave: () => void;
  onReset: () => void;
}) {
  return (
    <>
      {error && (
        <p className="mt-3 flex items-center gap-2 text-xs text-warn" role="status">
          <span className="dot shrink-0 bg-warn" />
          {error}
        </p>
      )}
      <div className="mt-4 flex items-center gap-2 pt-1">
        <Button size="sm" variant="primary" onClick={onSave} disabled={!changed || !!error || busy}>
          保存并即时生效
        </Button>
        <Button size="sm" onClick={onReset} disabled={!changed || busy}>
          撤销
        </Button>
        {changed && <span className="tag tag-warn">未保存</span>}
      </div>
    </>
  );
}

function AutopilotCard({
  setting,
  reload,
  onDirty,
}: {
  setting: AutopilotSetting;
  reload: () => void;
  onDirty: (name: string, dirty: boolean) => void;
}) {
  const [draft, setDraft] = useState<AutopilotSetting>(setting);
  const [busy, setBusy] = useState(false);
  const base = useRef(setting);
  useEffect(() => {
    setDraft((prev) => (sameJson(prev, base.current) ? setting : prev));
    base.current = setting;
  }, [setting]);
  const changed = !sameJson(draft, setting);
  useEffect(() => onDirty("setting:autopilot", changed), [changed, onDirty]);
  useEffect(() => () => onDirty("setting:autopilot", false), [onDirty]);
  const err = validateAutopilot(draft);
  const save = async () => {
    if (!changed || err || busy) return;
    setBusy(true);
    await act(
      { action: "setAutopilot", autopilot: draft },
      { done: draft.enabled ? "已保存：Autopilot 即刻生效" : "已关闭 Autopilot 并取消挂起冷却" },
    );
    setBusy(false);
    reload();
  };
  return (
    <article className={clsx("flex flex-col rounded-lg border bg-raised p-5 shadow-soft transition-opacity md:col-span-2", busy && "opacity-70")} aria-busy={busy || undefined}>
      <div className="flex items-start justify-between gap-3">
        <div>
          <h3 className="h-card">Autopilot 连续自主推进</h3>
          <p className="mt-1 text-sm text-ink-2">
            Principal 队列排空且无在途任务时，经短冷却自动发起 P2 推进；无活跃目标零消耗跳过，遇新用户消息/任务结项立即抢占，连续无推进自动熔断。
          </p>
        </div>
        <span className={clsx("tag shrink-0", draft.enabled ? "tag-accent" : "")}>{draft.enabled ? "已开启" : "已关闭"}</span>
      </div>
      <label className="mt-4 flex w-fit cursor-pointer items-center gap-2.5 text-sm font-medium text-ink">
        <input
          type="checkbox"
          className="h-4 w-4 accent-accent"
          checked={draft.enabled}
          disabled={busy}
          onChange={(e) => setDraft({ ...draft, enabled: e.target.checked })}
        />
        启用 Autopilot（关闭后立刻取消等待中的冷却）
      </label>
      <div className="mt-4 grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
        <NumberField
          label="冷却时间（秒）"
          hint="autopilot.cooldownSecs"
          value={draft.cooldownSecs}
          min={5}
          max={86_400}
          disabled={busy}
          onChange={(cooldownSecs) => setDraft({ ...draft, cooldownSecs })}
        />
        <NumberField
          label="最大连续轮次"
          hint="autopilot.maxConsecutivePasses"
          value={draft.maxConsecutivePasses}
          min={1}
          max={200}
          disabled={busy}
          onChange={(maxConsecutivePasses) => setDraft({ ...draft, maxConsecutivePasses })}
        />
        <NumberField
          label="无推进/报错熔断阈值"
          hint="autopilot.maxConsecutiveNoops"
          value={draft.maxConsecutiveNoops}
          min={1}
          max={50}
          disabled={busy}
          onChange={(maxConsecutiveNoops) => setDraft({ ...draft, maxConsecutiveNoops })}
        />
        <NumberField
          label="每日 Token 上限"
          hint="autopilot.maxTokensPerDay"
          value={draft.maxTokensPerDay}
          min={1_000}
          max={100_000_000}
          step={10_000}
          disabled={busy}
          onChange={(maxTokensPerDay) => setDraft({ ...draft, maxTokensPerDay })}
        />
      </div>
      <CardFooter changed={changed} busy={busy} error={err} onSave={save} onReset={() => setDraft(setting)} />
    </article>
  );
}

function DmnCard({
  setting,
  reload,
  onDirty,
}: {
  setting: DmnSetting;
  reload: () => void;
  onDirty: (name: string, dirty: boolean) => void;
}) {
  const [draft, setDraft] = useState<DmnSetting>(setting);
  const [busy, setBusy] = useState(false);
  const base = useRef(setting);
  useEffect(() => {
    setDraft((prev) => (sameJson(prev, base.current) ? setting : prev));
    base.current = setting;
  }, [setting]);
  const changed = !sameJson(draft, setting);
  useEffect(() => onDirty("setting:dmn", changed), [changed, onDirty]);
  useEffect(() => () => onDirty("setting:dmn", false), [onDirty]);
  const err = validateDmn(draft);
  const save = async () => {
    if (!changed || err || busy) return;
    setBusy(true);
    await act(
      { action: "setDmn", dmn: draft },
      { done: draft.enabled ? "已保存：DMN 热更新生效" : "已关闭 DMN 空闲巡视" },
    );
    setBusy(false);
    reload();
  };
  return (
    <article className={clsx("flex flex-col rounded-lg border bg-raised p-5 shadow-soft transition-opacity", busy && "opacity-70")} aria-busy={busy || undefined}>
      <div className="flex items-start justify-between gap-3">
        <div>
          <h3 className="h-card">DMN 空闲巡视</h3>
          <p className="mt-1 text-sm text-ink-2">长时间空闲时回顾目标、任务、日程与收件箱，预算与 GoalReview 独立核算。</p>
        </div>
        <span className={clsx("tag shrink-0", draft.enabled ? "tag-accent" : "")}>{draft.enabled ? "已开启" : "已关闭"}</span>
      </div>
      <label className="mt-4 flex w-fit cursor-pointer items-center gap-2.5 text-sm font-medium text-ink">
        <input
          type="checkbox"
          className="h-4 w-4 accent-accent"
          checked={draft.enabled}
          disabled={busy}
          onChange={(e) => setDraft({ ...draft, enabled: e.target.checked })}
        />
        启用 DMN 空闲巡视
      </label>
      <div className="mt-4 grid gap-3 sm:grid-cols-2">
        <NumberField
          label="空闲阈值（分钟）"
          hint="dmn.idleMinutes"
          value={draft.idleMinutes}
          min={1}
          max={10_080}
          disabled={busy}
          onChange={(idleMinutes) => setDraft({ ...draft, idleMinutes })}
        />
        <NumberField
          label="最小间隔（分钟）"
          hint="dmn.minGapHours"
          value={draft.minIntervalMinutes}
          min={1}
          max={10_080}
          disabled={busy}
          onChange={(minIntervalMinutes) => setDraft({ ...draft, minIntervalMinutes })}
        />
        <NumberField
          label="保底巡视周期（小时）"
          hint="dmn.everyHours（0 关闭）"
          value={draft.everyHours}
          min={0}
          max={720}
          step={0.5}
          disabled={busy}
          onChange={(everyHours) => setDraft({ ...draft, everyHours })}
        />
        <NumberField
          label="每日最多轮次"
          hint="dmn.maxPassesPerDay"
          value={draft.maxPassesPerDay}
          min={1}
          max={500}
          disabled={busy}
          onChange={(maxPassesPerDay) => setDraft({ ...draft, maxPassesPerDay })}
        />
        <NumberField
          label="每日 Token 上限"
          hint="dmn.dailyTokens"
          value={draft.maxTokensPerDay}
          min={1_000}
          max={100_000_000}
          step={10_000}
          disabled={busy}
          onChange={(maxTokensPerDay) => setDraft({ ...draft, maxTokensPerDay })}
        />
      </div>
      <CardFooter changed={changed} busy={busy} error={err} onSave={save} onReset={() => setDraft(setting)} />
    </article>
  );
}

function GoalsCard({
  setting,
  reload,
  onDirty,
}: {
  setting: GoalsSetting;
  reload: () => void;
  onDirty: (name: string, dirty: boolean) => void;
}) {
  const [draft, setDraft] = useState<GoalsSetting>(setting);
  const [busy, setBusy] = useState(false);
  const base = useRef(setting);
  useEffect(() => {
    setDraft((prev) => (sameJson(prev, base.current) ? setting : prev));
    base.current = setting;
  }, [setting]);
  const changed = !sameJson(draft, setting);
  useEffect(() => onDirty("setting:goals", changed), [changed, onDirty]);
  useEffect(() => () => onDirty("setting:goals", false), [onDirty]);
  const err = validateGoals(draft);
  const save = async () => {
    if (!changed || err || busy) return;
    setBusy(true);
    await act(
      { action: "setGoals", goals: draft },
      { done: draft.reviewEveryHours > 0 ? "已保存：目标巡检周期热更新生效" : "已关闭定时目标巡检" },
    );
    setBusy(false);
    reload();
  };
  return (
    <article className={clsx("flex flex-col rounded-lg border bg-raised p-5 shadow-soft transition-opacity", busy && "opacity-70")} aria-busy={busy || undefined}>
      <div className="flex items-start justify-between gap-3">
        <div>
          <h3 className="h-card">GoalReview 定时目标巡检</h3>
          <p className="mt-1 text-sm text-ink-2">按固定周期审视活跃目标并推进关键里程碑；拥有独立预算池，不会与 DMN 互相饿死。</p>
        </div>
        <span className={clsx("tag shrink-0", draft.reviewEveryHours > 0 ? "tag-accent" : "")}>
          {draft.reviewEveryHours > 0 ? `每 ${draft.reviewEveryHours} 小时` : "已关闭"}
        </span>
      </div>
      <div className="mt-4 grid gap-3 sm:grid-cols-2">
        <NumberField
          label="巡检周期（小时）"
          hint="goals.reviewEveryHours（0 关闭）"
          value={draft.reviewEveryHours}
          min={0}
          max={720}
          step={0.5}
          disabled={busy}
          onChange={(reviewEveryHours) => setDraft({ ...draft, reviewEveryHours })}
        />
        <NumberField
          label="每日最多巡检次数"
          hint="goals.maxReviewsPerDay"
          value={draft.maxReviewsPerDay}
          min={1}
          max={500}
          disabled={busy}
          onChange={(maxReviewsPerDay) => setDraft({ ...draft, maxReviewsPerDay })}
        />
        <NumberField
          label="每日 Token 上限"
          hint="goals.maxTokensPerDay"
          value={draft.maxTokensPerDay}
          min={1_000}
          max={100_000_000}
          step={10_000}
          disabled={busy}
          onChange={(maxTokensPerDay) => setDraft({ ...draft, maxTokensPerDay })}
        />
      </div>
      <CardFooter changed={changed} busy={busy} error={err} onSave={save} onReset={() => setDraft(setting)} />
    </article>
  );
}

/** Combined 7x24h autonomous progression section shown on the Settings page. */
export function AutonomySection({
  dmn,
  goals,
  autopilot,
  reload,
  onDirty,
  className,
}: {
  dmn: DmnSetting;
  goals: GoalsSetting;
  autopilot: AutopilotSetting;
  reload: () => void;
  onDirty: (name: string, dirty: boolean) => void;
  className?: string;
}) {
  return (
    <section className={className}>
      <SectionTitle>自主推进与预算（热更新）</SectionTitle>
      <p className="-mt-1.5 mb-4 text-xs text-ink-3">
        修改后直接写入用户全局 <span className="font-mono">~/.nypi/settings.json</span> 并立即热生效，无需重启 Hub；项目级配置无法放宽以下开关与上限。
      </p>
      <div className="grid gap-3 md:grid-cols-2">
        <AutopilotCard setting={autopilot} reload={reload} onDirty={onDirty} />
        <DmnCard setting={dmn} reload={reload} onDirty={onDirty} />
        <GoalsCard setting={goals} reload={reload} onDirty={onDirty} />
      </div>
    </section>
  );
}
