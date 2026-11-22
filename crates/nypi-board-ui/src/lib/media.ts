// Media queries as hooks: the wide layout starts at 900px (spec §4.3, phone below).
import { useEffect, useRef, useState } from "react";

export function useMedia(query: string): boolean {
  const [matches, setMatches] = useState(() => typeof window !== "undefined" && window.matchMedia(query).matches);
  useEffect(() => {
    const list = window.matchMedia(query);
    const on = () => setMatches(list.matches);
    on();
    list.addEventListener("change", on);
    return () => list.removeEventListener("change", on);
  }, [query]);
  return matches;
}

export const useWide = () => useMedia("(min-width: 900px)");
export const useReducedMotion = () => useMedia("(prefers-reduced-motion: reduce)");

/** NyPi.app's window (decision D103): its user agent names `NyPiApp`. */
export const inApp = typeof navigator !== "undefined" && navigator.userAgent.includes("NyPiApp");

/** An element's width in CSS pixels, kept current: charts draw at it, so their text stays its size. */
export function useWidth<T extends HTMLElement>(fallback = 640): [React.RefObject<T>, number] {
  const ref = useRef<T>(null);
  const [width, setWidth] = useState(fallback);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const observer = new ResizeObserver(([entry]) => setWidth(Math.max(240, Math.round(entry.contentRect.width))));
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  return [ref, width];
}
