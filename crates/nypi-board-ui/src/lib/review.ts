// The words of the Global Duty Review (decision D145) wherever the page shows one of its passes:
// why it ran and what came of it. The pass log is older than the review, so the reasons of the
// three engines it replaced are still read.

const WHY: Record<string, string> = {
  quiet: "没有任务运行时",
  periodic: "任务运行期间的定时复盘",
  manual: "手动发起",
  // Written before decision D145.
  idle: "空闲巡视（旧）",
  interval: "定时巡视（旧）",
  goalReview: "目标巡检（旧）",
  autopilot: "Autopilot（旧）",
};

const OUTCOME: Record<string, string> = { nothing: "无需处理", note: "已处理", failed: "未能完成" };

/** Why a review ran, in words; a reason the page does not know is shown as it is. */
export function whyLabel(why: string): string {
  return WHY[why] ?? why;
}

/** What came of a review, in words. */
export function outcomeLabel(outcome: string): string {
  return OUTCOME[outcome] ?? outcome;
}

/** The tag a review's outcome is drawn with: one that failed stands out, one that did nothing does not. */
export function outcomeTag(outcome: string): string {
  return outcome === "failed" ? "tag tag-err" : outcome === "note" ? "tag tag-accent" : "tag";
}
