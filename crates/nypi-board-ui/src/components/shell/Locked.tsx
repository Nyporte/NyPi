// A board that does not know this browser: what to open instead. It asks again every few seconds,
// so a board that only restarted lets the page back in by itself, where it was.
import { LockKeyhole } from "lucide-react";
import { useEffect } from "react";
import { hello } from "@/api/client";

export function Locked() {
  useEffect(() => {
    const timer = window.setInterval(() => void hello(), 5000);
    return () => window.clearInterval(timer);
  }, []);
  return (
    <div className="grid min-h-dvh place-items-center bg-canvas px-6">
      <div className="w-full max-w-[420px] text-center">
        <div className="mx-auto mb-6 grid h-12 w-12 place-items-center rounded-lg border bg-raised text-ink-2 shadow-lift">
          <LockKeyhole className="h-5 w-5 stroke-[1.75]" />
        </div>
        <h1 className="h-page">看板已锁定</h1>
        <p className="mt-3 text-md text-ink-2">
          打开 <code className="rounded-sm bg-ink/[0.06] px-1.5 py-0.5 text-sm">nypi board</code> 输出的链接：它带有令牌，之后此浏览器会记住。
          在手机上，扫码或粘贴局域网链接。
        </p>
        <button type="button" className="btn mt-7" onClick={() => window.location.reload()}>
          已打开，重试
        </button>
      </div>
    </div>
  );
}
