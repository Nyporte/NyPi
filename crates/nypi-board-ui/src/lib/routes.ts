// The board's addresses: the ones before D107, mapped to where they live now (so old links and
// NyPi.app's notifications keep working), and what a page keeps in its own address.
import type React from "react";
import { useEffect } from "react";
import { useNavigate, useSearchParams } from "react-router-dom";

/** Whether a link's `href` is one of the board's own pages, to be routed in place: a path from
 * the root. `//host/…` (and `/\host/…`, which browsers read the same way) names another site
 * with the page's scheme, and opens outside like any other. */
export function isBoardPath(href: string | null | undefined): href is string {
  return !!href && href.startsWith("/") && !href.startsWith("//") && !href.startsWith("/\\");
}

/** Where an old address goes, or null when it is a current one. */
export function legacyRedirect(pathname: string, search: string): string | null {
  const q = new URLSearchParams(search);
  const path = pathname.replace(/\/+$/, "") || "/";
  switch (path) {
    case "/chat":
      return "/";
    case "/vault": {
      const goal = q.get("goal");
      return goal ? `/work?tab=goals&goal=${encodeURIComponent(goal)}` : "/brain?tab=vault";
    }
    case "/notes": {
      const p = q.get("path");
      return p ? `/brain?tab=vault&path=${encodeURIComponent(p)}` : "/brain?tab=vault";
    }
    case "/principal":
    case "/activity":
      return "/traces";
    case "/devices":
      return "/health?tab=devices";
    case "/system":
      return "/health?tab=system";
    default:
      return null;
  }
}

/** The page came here from another page of the board (react-router's `BrowserRouter` counts its
 * entries in `history.state.idx`), so going back stays in the board. */
export function cameFromBoard(): boolean {
  const state = window.history.state as { idx?: number } | null;
  return typeof state?.idx === "number" && state.idx > 0;
}

/** The parameters a page's next address begins from: those of `search`, never the board's `token`
 * (D133). The board takes it off a link before the page loads; were one ever here, changing a
 * filter would write it into the history again. */
export function pageParams(search: string | URLSearchParams): URLSearchParams {
  const q = new URLSearchParams(search);
  q.delete("token");
  return q;
}

/** The search of an address without the keys that belong to one subject (`span` of a trace), so a
 * list keeps its filters as the subject changes. */
export function withoutKeys(search: string | URLSearchParams, keys: string[]): string {
  const q = pageParams(search);
  for (const k of keys) q.delete(k);
  const s = q.toString();
  return s ? `?${s}` : "";
}

/** `/api/traces`'s query from the Traces page's address: the window, the words, a status or
 * anomaly, and an origin, which combine. */
export function traceListQuery(params: URLSearchParams, limit: number): string {
  const q = new URLSearchParams();
  q.set("hours", params.get("hours") || "168");
  q.set("limit", String(limit));
  for (const key of ["anomaly", "origin", "q"]) {
    const value = params.get(key)?.trim();
    if (value) q.set(key, value);
  }
  return q.toString();
}

/** A page's back link: back in history when the page was opened from another page of the board
 * (then it reads "Back", since that page may be any), else to `fallback` by name. */
export function useBackLink(fallback: string, name: string): { to: string; label: string; onClick: (e: React.MouseEvent) => void } {
  const navigate = useNavigate();
  const back = cameFromBoard();
  return {
    to: fallback,
    label: back ? "Back" : name,
    onClick: (e) => {
      if (!back || e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
      e.preventDefault();
      navigate(-1);
    },
  };
}

function remembered(key: string): string | null {
  try {
    return window.sessionStorage.getItem(`nypi.tab.${key}`);
  } catch {
    return null;
  }
}

function remember(key: string, search: string) {
  try {
    window.sessionStorage.setItem(`nypi.tab.${key}`, search);
  } catch {
    // Storage refused (a private window): the tab simply opens fresh.
  }
}

/** The current `?tab=` among `ids` (the first when none), like `useTab`, but each tab keeps the
 * rest of its address (`?path=` in the Vault, `?goal=` in Goals) for this browser tab's session,
 * so coming back to it opens where it was left. */
export function useRememberedTab(view: string, ids: string[]): [string, (id: string) => void] {
  const [params, setParams] = useSearchParams();
  const asked = params.get("tab");
  const current = asked && ids.includes(asked) ? asked : ids[0];
  const search = pageParams(params).toString();
  useEffect(() => remember(`${view}:${current}`, search), [view, current, search]);
  const choose = (id: string) => {
    if (id === current) return;
    const next = new URLSearchParams(remembered(`${view}:${id}`) ?? "");
    if (id === ids[0]) next.delete("tab");
    else next.set("tab", id);
    setParams(next);
  };
  return [current, choose];
}
