// An empty conversation: a greeting and a few ways to begin. In a home where no model was chosen
// yet it says so, and leads to the card where the work's is chosen: chat and the Principal run on
// it until they are given their own (decision D152).
import { Link } from "react-router-dom";
import { modelCardHref } from "@/lib/routes";
import { useBoard } from "@/store";

const STARTS = ["我今天有哪些事？", "总结一下我不在时你做了什么。", "这周你自己打算做些什么？"];

function greeting(): string {
  const h = new Date().getHours();
  return h < 5 ? "晚上好" : h < 12 ? "早上好" : h < 18 ? "下午好" : "晚上好";
}

export function Welcome({ onPick }: { onPick: (text: string) => void }) {
  const hasModel = useBoard((s) => s.now?.planes?.chat.hasModel ?? true);
  return (
    <div className="my-auto flex flex-col items-center py-16 text-center">
      <img src="/assets/icon.svg" alt="" className="h-12 w-12 rounded-md shadow-lift" />
      <h1 className="display mt-7 text-4xl text-ink">{greeting()}</h1>
      <p className="mt-2 max-w-[44ch] text-md text-ink-2">
        {hasModel ? (
          "Lucia 在线。有事直接问，复杂的工作她会交给 Principal 和 Worker。"
        ) : (
          <>
            还没有选择模型。
            <Link to={modelCardHref("work")} className="link">
              去设置里为 Worker 选一个
            </Link>
            ，Chat 和 Principal 默认与它相同，Lucia 就能在这里和你对话。
          </>
        )}
      </p>
      <div className="mt-8 flex flex-wrap justify-center gap-2">
        {STARTS.map((s) => (
          <button key={s} type="button" className="chip h-8 px-3.5 text-sm" onClick={() => onPick(s)}>
            {s}
          </button>
        ))}
      </div>
    </div>
  );
}
