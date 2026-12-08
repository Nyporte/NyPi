// The Outbox (Health › 发件箱): the notices waiting to reach the user (Telegram, mail) and how each
// went: where it was delivered, where it failed, and how many tries it took. Read from the Brain's
// assets answer, which carries it.
import { Inbox } from "lucide-react";
import type { AssetsView } from "@/api/types";
import { ago, plural } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { Empty, ErrorNote, SectionTitle, Skeleton, StatusTag } from "@/components/ui";

export function Outbox() {
  const { data, error, reload } = useApi<AssetsView>("/api/brain/assets", 60_000);
  if (!data) return error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={8} />;
  const pending = data.outbox.filter((o) => o.status === "pending").length;
  const failed = data.outbox.filter((o) => o.failed.length > 0).length;
  return (
    <section>
      {error && (
        <div className="mb-4">
          <ErrorNote stale error={error} onRetry={reload} />
        </div>
      )}
      <SectionTitle
        aside={
          <span className="num">
            {pending} 条待发
            {failed > 0 && <span className="text-err"> · {failed} 条有失败</span>}
          </span>
        }
      >
        发件箱
      </SectionTitle>
      {data.outbox.length === 0 ? (
        <Empty compact icon={<Inbox />} title="发件箱为空">
          Lucia 发给你的通知（Telegram、邮件）在送达前会在这里等待。
        </Empty>
      ) : (
        <ul className="divide-y divide-ink/[0.06] overflow-hidden rounded-lg border bg-raised shadow-soft">
          {data.outbox.map((o) => (
            <li key={o.id} className="grid gap-x-4 gap-y-1 px-5 py-3.5 md:grid-cols-[110px_1fr_auto]">
              <div className="flex items-center gap-2 md:block">
                <StatusTag status={o.status} />
                <p className="num text-2xs text-ink-3 md:mt-1">{ago(o.at)}</p>
              </div>
              <div className="min-w-0">
                <p className="text-sm text-ink">{o.text}</p>
                <p className="mt-0.5 text-2xs text-ink-3">
                  {o.source}
                  {o.level && <> · {o.level}</>}
                  {o.task && <> · {o.task}</>}
                </p>
              </div>
              <div className="num text-2xs text-ink-3 md:text-right">
                {o.delivered.length > 0 && <p className="text-ok">已送达 {o.delivered.join("、")}</p>}
                {o.failed.length > 0 && <p className="text-err">失败：{o.failed.join("、")}</p>}
                <p>
                  {plural(o.attempts, "次尝试")}
                  {o.lastAttempt && ` · ${ago(o.lastAttempt)}`}
                </p>
              </div>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
