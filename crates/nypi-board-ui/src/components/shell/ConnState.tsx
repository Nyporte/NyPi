// Whether the page is live: the one stream's state, in a word and a dot.
import clsx from "clsx";
import { useBoard } from "@/store";

export function ConnState({ compact }: { compact?: boolean }) {
  const conn = useBoard((s) => s.conn);
  const words = conn === "live" ? "Live" : conn === "connecting" ? "Connecting" : "Reconnecting";
  return (
    <span className="inline-flex items-center gap-2 text-xs text-ink-3" title={conn === "live" ? "The page follows the board as it changes" : "The live stream is reconnecting"}>
      <span className={clsx("dot h-[6px] w-[6px]", conn === "live" ? "bg-ok" : "breathe bg-warn text-warn")} />
      {!compact && words}
    </span>
  );
}
