// Brain's tabs as they are drawn (decision D149): the Global Duty Review by its one name, under
// the tab id `review`, with an address that still names the tab `dmn` led there; and a review's
// reason and outcome said in the page's words, never as the pass log's tags. Drawn to text, so no
// browser is needed.
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { StaticRouter } from "react-router-dom/server";
import { describe, expect, it } from "vitest";
import { golden } from "@/api/golden";
import { legacyRedirect } from "@/lib/routes";
import { ACTIVATION_KIND, REVIEW, REVIEW_OUTCOME, REVIEW_WHY, TRACE_ORIGIN } from "@/lib/words";
import { BrainView } from "./BrainView";
import { OUTCOME_TONE } from "./Review";

const at = (location: string) => renderToStaticMarkup(createElement(StaticRouter, { location }, createElement(BrainView)));
/** The tabs drawn: each one's label, and whether it is the one open. */
const tabs = (html: string) => [...html.matchAll(/<button role="tab" type="button" aria-selected="(true|false)" class="tab">([^<]+)/g)].map((m) => `${m[2]}:${m[1]}`);

describe("Brain's tab for the Global Duty Review", () => {
  it("is named as the review is everywhere, and opens at ?tab=review", () => {
    const html = at("/brain?tab=review");
    expect(tabs(html)).toEqual(["Vault:false", "Memory:false", "Portrait:false", "自省:false", `${REVIEW}:true`, "资产:false"]);
    expect(REVIEW).toBe("全局履职复盘");
    expect([ACTIVATION_KIND.idle, TRACE_ORIGIN.dmn]).toEqual([REVIEW, REVIEW]);
  });

  it("leads an address saved with the tab's older id to it, with the rest of the address", () => {
    expect(legacyRedirect("/brain", "?tab=dmn")).toBe("/brain?tab=review");
    expect(legacyRedirect("/brain", "?tab=review")).toBeNull();
  });
});

describe("the words of a Global Duty Review", () => {
  it("names the two clocks and a review asked for by hand", () => {
    expect([REVIEW_WHY.quiet, REVIEW_WHY.periodic, REVIEW_WHY.manual]).toEqual(["没有任务运行时", "任务运行期间的定时复盘", "手动发起"]);
  });

  it("still reads the reasons of the engines it replaced, each marked as older", () => {
    expect(golden.ReviewWhy).toEqual(["quiet", "periodic", "manual", "idle", "interval", "goalReview", "autopilot"]);
    for (const older of golden.ReviewWhy.slice(3)) expect(REVIEW_WHY[older]).toContain("（旧）");
    for (const now of golden.ReviewWhy.slice(0, 3)) expect(REVIEW_WHY[now]).not.toContain("（旧）");
  });

  it("says what came of a review, and marks only what deserves a look", () => {
    expect(golden.ReviewOutcome.map((outcome) => REVIEW_OUTCOME[outcome])).toEqual(["无需处理", "已处理", "未能完成"]);
    expect(golden.ReviewOutcome.map((outcome) => OUTCOME_TONE[outcome])).toEqual(["", "tag-accent", "tag-err"]);
  });
});
