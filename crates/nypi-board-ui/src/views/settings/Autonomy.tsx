// The Global Duty Review on the Settings page (decisions D145, D149): one card with one switch, 关闭 or
// 开启, saved the moment it is pressed (there is no draft and nothing else to set), and beside it
// what the review does by itself, as the board reports it. The two clocks are read from the wire,
// never written here; the day's count is a count, with no limit beside it (decision D146). No
// inline `style` (the board's Content-Security-Policy).
import clsx from "clsx";
import { useEffect, useState } from "react";
import { act } from "@/api/client";
import type { Action, ActionResult, GlobalReviewSetting, ReviewView } from "@/api/types";
import { ago } from "@/lib/format";
import { REVIEW, REVIEW_OUTCOME } from "@/lib/words";
import { ErrorNote, SectionTitle } from "@/components/ui";
import { useApi } from "@/lib/useApi";

/** Minutes as the card says them: 10 分钟, 1 小时, 90 分钟. */
function span(minutes: number): string {
  return minutes >= 60 && minutes % 60 === 0 ? `${minutes / 60} 小时` : `${minutes} 分钟`;
}

/** The rule of the two clocks, in one sentence. */
export function cadenceLine(review: Pick<GlobalReviewSetting, "quietMinutes" | "periodicMinutes">): string {
  return `没有任务运行时，每 ${span(review.quietMinutes)}复盘一次；任务持续运行时，每 ${span(review.periodicMinutes)}复盘一次。`;
}

/** The live review endpoint returns newest first and counts all passes since local midnight. */
export function standingLine(review: Pick<ReviewView, "usedToday" | "passes">, now = Date.now()): string {
  const today = review.usedToday > 0 ? `今日已复盘 ${review.usedToday} 次` : "今日尚未复盘";
  const last = review.passes[0];
  return last ? `${today}，上次 ${ago(last.at, now)}（${REVIEW_OUTCOME[last.outcome]}）。` : `${today}。`;
}

/** A broken history is local to this read. All configuration controls keep working. */
function ReviewHistory() {
  const { data, error, reload } = useApi<ReviewView>("/api/brain/review", 60_000);
  if (error) return <ErrorNote compact error={error} onRetry={reload} />;
  return <p className="mt-2 text-xs text-ink-3" role="status">{data ? standingLine(data) : "正在读取复盘记录…"}</p>;
}

/** Save the switch. The board writes `globalReview.enabled` and the hub follows it at once. */
export async function saveReview(enabled: boolean, send: (action: Action, opts?: { done?: string }) => Promise<ActionResult> = act): Promise<boolean> {
  const result = await send({ action: "setGlobalReview", enabled }, { done: enabled ? "已开启：即刻生效" : "已关闭：即刻生效" });
  return result.ok;
}

function ReviewCard({ review, reload }: { review: GlobalReviewSetting; reload: () => void }) {
  // What is shown is the user's last press until the board says otherwise, so the switch never
  // flips back while the settings are read again.
  const [shown, setShown] = useState(review.enabled);
  const [busy, setBusy] = useState(false);
  useEffect(() => setShown(review.enabled), [review]);
  const choose = async (enabled: boolean) => {
    if (busy || enabled === shown) return;
    setShown(enabled);
    setBusy(true);
    const saved = await saveReview(enabled);
    setBusy(false);
    if (!saved) setShown(review.enabled);
    reload();
  };
  return (
    <article className={clsx("rounded-lg border bg-raised p-5 shadow-soft transition-opacity", busy && "opacity-70")} aria-busy={busy || undefined}>
      {/* The name and its switch share a row at every width; what it does reads beneath, full width. */}
      <div className="flex items-center justify-between gap-4">
        <h3 className="h-card min-w-0">{REVIEW}</h3>
        <div className="segmented shrink-0" role="group" aria-label={REVIEW}>
          <button type="button" aria-pressed={!shown} disabled={busy} onClick={() => choose(false)}>
            关闭
          </button>
          <button type="button" aria-pressed={shown} disabled={busy} onClick={() => choose(true)}>
            开启
          </button>
        </div>
      </div>
      <p className="mt-2 max-w-[640px] text-sm text-ink-2">
        Lucia 以总经理的身份逐项履职：盯住进行中的任务，核对承诺是否兑现，推进目标并把验证过的工作直接落地；清单上的事做完了或正在等你时，继续做更深一层的排查、准备与沉淀。没有值得你看的结果，就不打扰你。
      </p>
      <p className={clsx("mt-4 text-sm", shown ? "text-ink" : "text-ink-3")}>{cadenceLine(review)}</p>
      {shown ? <ReviewHistory /> : <p className="mt-2 text-xs text-ink-3" role="status">已关闭：不会自动复盘。需要时运行 nypi review run，请 Principal 复盘一次。</p>}
    </article>
  );
}

/** The one thing there is to set of what Lucia does unasked. */
export function AutonomySection({ review, reload, className }: { review: GlobalReviewSetting; reload: () => void; className?: string }) {
  return (
    <section className={className}>
      <SectionTitle aside="开关即时生效，无需重启 Hub">自主推进</SectionTitle>
      <ReviewCard review={review} reload={reload} />
    </section>
  );
}
