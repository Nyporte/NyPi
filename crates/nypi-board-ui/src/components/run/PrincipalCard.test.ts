// A temporary read failure and a genuine zero bill have different meanings on the live card.
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import type { PrincipalCard as Principal } from "@/api/types";
import { PrincipalCard } from "./PrincipalCard";

it("shows unavailable spending separately from a measured zero", () => {
  // An idle Principal shows today's spending in the same card used by the active pool.
  const render = (costToday: Principal["costToday"]) => {
    const principal: Principal = { model: "", active: null, suspended: [], queued: [], decisionsToday: 0, costToday, live: null };
    return renderToStaticMarkup(createElement(PrincipalCard, { principal, live: null }));
  };
  expect(render(null)).toContain("开销暂不可用");
  expect(render(null)).not.toContain("$0");
  expect(render(0)).toContain("$0");
});
