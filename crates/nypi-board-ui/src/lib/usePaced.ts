// The hook that shows streaming text at a steady pace (lib/pace.ts), a whole word at a time: one
// animation frame at a time while there is more to show, and nothing at all once it has caught up.
import { useEffect, useRef, useState } from "react";
import { cutAt, startPace, stepPace, wordEnd, type Pace } from "./pace";

/** `text` as far as the steady reveal has got. It starts at `from` (by default all of `text`, so a
 * page opened mid-reply does not play back what was already written); text that changes other than
 * by growing is shown as it is. */
export function usePacedText(text: string, done: boolean, from?: number): string {
  const [shown, setShown] = useState(() => Math.min(text.length, from ?? text.length));
  const pace = useRef<Pace | null>(null);
  const latest = useRef({ text, done });
  latest.current = { text, done };
  const before = useRef(text);

  useEffect(() => {
    // Not a continuation of what is shown (a retried reply): start again from where they agree.
    const was = cutAt(before.current, shown);
    before.current = text;
    if (!text.startsWith(was)) {
      let same = 0;
      while (same < text.length && text[same] === was[same]) same += 1;
      pace.current = null;
      setShown(same);
      return;
    }
    if (shown >= text.length) return;
    let frame = 0;
    let last = performance.now();
    pace.current ??= startPace(shown, last);
    const tick = (now: number) => {
      const dt = Math.min(0.1, (now - last) / 1000);
      last = now;
      const { text: target, done: whole } = latest.current;
      const next = stepPace(pace.current!, target.length, now, dt, whole);
      pace.current = next;
      // Whole words only: the page fades each one in as it comes (Markdown.tsx).
      const count = next.shown >= target.length ? target.length : wordEnd(target, next.shown);
      setShown((was) => (was === count ? was : count));
      if (count < target.length) frame = requestAnimationFrame(tick);
    };
    frame = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(frame);
    // The loop reads the latest text itself; it is started again only when it stopped.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [text, done, shown >= text.length]);

  return cutAt(text, shown);
}
