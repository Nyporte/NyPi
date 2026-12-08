// Whether the page is live: the one stream's state. Live, it is a small still dot that says nothing
// more; connecting or down, it says so in words, in the warning colour, since what the page shows
// may then be behind.
import clsx from "clsx";
import { useBoard } from "@/store";

export function ConnState({ compact }: { compact?: boolean }) {
  const conn = useBoard((s) => s.conn);
  if (conn === "live") {
    return (
      <span className="inline-flex h-8 w-5 items-center justify-center" title="实时：页面随看板实时更新" role="status" aria-label="实时">
        <span className="dot h-[6px] w-[6px] bg-ok opacity-60" />
      </span>
    );
  }
  const words = conn === "connecting" ? "连接中" : "重连中";
  return (
    <span
      className={clsx("inline-flex items-center gap-1.5 rounded-full text-xs font-medium text-warn", compact ? "px-0" : "bg-warn/[0.08] px-2.5 py-1")}
      title="实时连接正在重连，显示的内容可能滞后"
      role="status"
    >
      <span className="dot breathe h-[6px] w-[6px] bg-warn text-warn" />
      {words}
    </span>
  );
}
