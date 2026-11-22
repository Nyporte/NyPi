// An empty conversation: a greeting and a few ways to begin.
import { useBoard } from "@/store";

const STARTS = ["What is on my plate today?", "Summarise what you did while I was away.", "What are you planning on your own this week?"];

function greeting(): string {
  const h = new Date().getHours();
  return h < 5 ? "Good evening" : h < 12 ? "Good morning" : h < 18 ? "Good afternoon" : "Good evening";
}

export function Welcome({ onPick }: { onPick: (text: string) => void }) {
  const chatOn = useBoard((s) => s.now?.planes?.chat.on ?? true);
  return (
    <div className="my-auto flex flex-col items-center py-16 text-center">
      <img src="/assets/icon.svg" alt="" className="h-12 w-12 rounded-[13px] shadow-lift" />
      <h1 className="display mt-7 text-[34px] text-ink">{greeting()}.</h1>
      <p className="mt-2 max-w-[44ch] text-md text-ink-2">
        {chatOn ? "Lucia is here. Ask for anything: she answers, and hands bigger work to the Principal and its Workers." : "Chat has no model yet. Choose one in Settings, and Lucia can talk with you here."}
      </p>
      <div className="mt-8 flex flex-wrap justify-center gap-2">
        {STARTS.map((s) => (
          <button key={s} type="button" className="chip h-8 px-3.5 text-[13px]" onClick={() => onPick(s)}>
            {s}
          </button>
        ))}
      </div>
    </div>
  );
}
