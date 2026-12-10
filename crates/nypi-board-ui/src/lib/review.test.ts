import { describe, expect, it } from "vitest";
import { outcomeLabel, outcomeTag, whyLabel } from "./review";

describe("the words of a Global Duty Review", () => {
  it("names the two clocks and a review asked for by hand", () => {
    expect([whyLabel("quiet"), whyLabel("periodic"), whyLabel("manual")]).toEqual(["没有任务运行时", "任务运行期间的定时复盘", "手动发起"]);
  });
  it("still reads the reasons of the engines it replaced, and shows an unknown one as it is", () => {
    for (const older of ["idle", "interval", "goalReview", "autopilot"]) expect(whyLabel(older)).toContain("（旧）");
    expect(whyLabel("somethingNew")).toBe("somethingNew");
  });
  it("says what came of a review, and marks only what deserves a look", () => {
    expect([outcomeLabel("nothing"), outcomeLabel("note"), outcomeLabel("failed"), outcomeLabel("other")]).toEqual(["无需处理", "已处理", "未能完成", "other"]);
    expect([outcomeTag("nothing"), outcomeTag("note"), outcomeTag("failed")]).toEqual(["tag", "tag tag-accent", "tag tag-err"]);
  });
});
