// A board that does not know this browser: what to open instead.
import { LockKeyhole } from "lucide-react";

export function Locked() {
  return (
    <div className="grid min-h-dvh place-items-center bg-canvas px-6">
      <div className="w-full max-w-[420px] text-center">
        <div className="mx-auto mb-6 grid h-12 w-12 place-items-center rounded-[14px] border bg-raised text-ink-2 shadow-lift">
          <LockKeyhole className="h-5 w-5 stroke-[1.75]" />
        </div>
        <h1 className="display text-[30px]">This board is locked</h1>
        <p className="mt-3 text-md text-ink-2">
          Open the link <code className="rounded-[5px] bg-ink/[0.06] px-1.5 py-0.5 text-[13px]">nypi board</code> printed: it carries the token,
          and this browser keeps it afterwards. On a phone, scan or paste the network link.
        </p>
        <button type="button" className="btn mt-7" onClick={() => window.location.reload()}>
          I opened it, try again
        </button>
      </div>
    </div>
  );
}
