// The board's addresses: the older ones, mapped to where they live now (so old links and
// NyPi.app's notifications keep working), and what a page keeps in its own address.
import type React from "react";
import { useEffect, useRef, useState } from "react";
import { useNavigate, useSearchParams } from "react-router-dom";
import type { ModelSlot } from "@/api/types";

/** A model's card on the Settings page: its id there, and the address that opens the page on it
 * (where a notice that a part has no model leads). */
export function modelCardId(slot: ModelSlot): string {
  return `model-${slot}`;
}

export function modelCardHref(slot: ModelSlot): string {
  return `/settings#${modelCardId(slot)}`;
}

/** Whether a link's `href` is one of the board's own pages, to be routed in place: a path from
 * the root. `//host/…` (and `/\host/…`, which browsers read the same way) names another site
 * with the page's scheme, and opens outside like any other. */
export function isBoardPath(href: string | null | undefined): href is string {
  return !!href && href.startsWith("/") && !href.startsWith("//") && !href.startsWith("/\\");
}

/** What a link in Markdown is: one to the board's own page, one within the page shown, one that
 * opens outside, or none (an address Markdown's sanitizer emptied, like `javascript:`), which is
 * shown as its text: an empty `href` would open this page again. */
export function linkKind(href: string | null | undefined): "board" | "fragment" | "outside" | "none" {
  if (!href?.trim()) return "none";
  if (href.startsWith("#")) return "fragment";
  return isBoardPath(href) ? "board" : "outside";
}

/** Where an old address goes, or null when it is a current one. What the old address asked for
 * goes along: the item a link points at, a note's path, the filters of the events. */
export function legacyRedirect(pathname: string, search: string): string | null {
  const q = new URLSearchParams(search);
  const path = pathname.replace(/\/+$/, "") || "/";
  switch (path) {
    case "/chat":
      return `/${withoutKeys(search, [])}`;
    case "/vault":
    case "/notes": {
      const goal = path === "/vault" ? q.get("goal") : null;
      if (goal) return `/work?tab=goals&goal=${encodeURIComponent(goal)}`;
      const p = q.get("path");
      return p ? `/brain?tab=vault&path=${encodeURIComponent(p)}` : "/brain?tab=vault";
    }
    case "/principal":
      return "/traces";
    case "/activity": {
      // Its plans were the Principal's work, which Traces shows; the rest is Raw Events, whose
      // words and window have names of their own beside the Traces tab's (`RawEvents.tsx`).
      if (q.get("view") === "plans") return "/traces";
      const next = new URLSearchParams({ tab: "raw" });
      for (const [old, key] of [["kind", "kind"], ["q", "eq"], ["hours", "ehours"]]) {
        const value = q.get(old);
        if (value) next.set(key, value);
      }
      return `/traces?${next}`;
    }
    case "/devices":
      return "/health?tab=devices";
    case "/system":
      // The System Map's own address, then its tab; the map is gone (decision D151), Health is not.
      return "/health";
    case "/brain": {
      // The Global Duty Review's tab was named for its pass log (`dmn`) before decision D149.
      if (q.get("tab") !== "dmn") return null;
      return `/brain?${withParam(search, "tab", "review")}`;
    }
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

/** The parameters of `search` with `key` set to `value`, or taken off when `value` is empty: a
 * filter's next address, never with the board's `token` (`pageParams`). */
export function withParam(search: string | URLSearchParams, key: string, value: string): URLSearchParams {
  const q = pageParams(search);
  if (value) q.set(key, value);
  else q.delete(key);
  return q;
}

/** A search field kept in the address as `key`: what is typed settles into it (trimmed, replacing
 * the history entry) after `ms` of quiet, and words the address brings (back, a link) fill the
 * field. Returns the field's words and their setter. */
export function useDebouncedParam(key: string, ms = 250): [string, (words: string) => void] {
  const [params, setParams] = useSearchParams();
  const value = params.get(key) ?? "";
  const [typed, setTyped] = useState(value);
  // The words last put into the address (or found there), so neither side echoes the other.
  const pushed = useRef(value);
  useEffect(() => {
    const words = typed.trim();
    if (words === pushed.current) return;
    const t = window.setTimeout(() => {
      pushed.current = words;
      // From the address as it is then: a filter chosen while typing is kept.
      setParams((now) => withParam(now, key, words), { replace: true });
    }, ms);
    return () => window.clearTimeout(t);
  }, [typed, key, ms, setParams]);
  useEffect(() => {
    if (value === pushed.current) return;
    pushed.current = value;
    setTyped(value);
  }, [value]);
  return [typed, setTyped];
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
 * (then it reads 返回 (back), since that page may be any), else to `fallback` by name. */
export function useBackLink(fallback: string, name: string): { to: string; label: string; onClick: (e: React.MouseEvent) => void } {
  const navigate = useNavigate();
  const back = cameFromBoard();
  return {
    to: fallback,
    label: back ? "返回" : name,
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

/** The tab an address asks for, among those a view has: the first when it names none, and when it
 * names one the view does not have (a tab since removed, as Health's `?tab=system`; a mistyped
 * one), so an old link opens the view and never an empty page. */
export function tabOf(asked: string | null, ids: readonly string[]): string {
  return asked !== null && ids.includes(asked) ? asked : ids[0];
}

/** The current `?tab=` among `ids` (the first when none), like `useTab`, but each tab keeps the
 * rest of its address (`?path=` in the Vault, `?goal=` in Goals) for this browser tab's session,
 * so coming back to it opens where it was left. */
export function useRememberedTab(view: string, ids: string[]): [string, (id: string) => void] {
  const [params, setParams] = useSearchParams();
  const current = tabOf(params.get("tab"), ids);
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
