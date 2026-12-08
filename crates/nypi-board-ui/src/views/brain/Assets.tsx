// Assets, the Outbox, and Specialists: what Lucia looks after (secrets only as `cred://` handles),
// the notices waiting to reach the user and how they went, and who she can hand work to.
import clsx from "clsx";
import { Bot, Inbox, KeyRound, Package } from "lucide-react";
import type { AssetsView } from "@/api/types";
import { ago, isPast, plural, until } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { Empty, ErrorNote, SectionTitle, Skeleton, StatusTag } from "@/components/ui";

export function Assets() {
  const { data, error, reload } = useApi<AssetsView>("/api/brain/assets", 60_000);
  if (!data) return error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={8} />;
  return (
    <div className="space-y-12">
      {error && <ErrorNote stale error={error} onRetry={reload} />}
      <section>
        <SectionTitle aside={data.assets.length}>资产</SectionTitle>
        {data.assets.length === 0 ? (
          <Empty compact icon={<Package />} title="暂无资产">
            Lucia 管理的域名、账号和服务器会显示在这里，密钥只以句柄形式出现。
          </Empty>
        ) : (
          <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
            {data.assets.map((a) => (
              <article key={a.id} className="flex flex-col rounded-lg border bg-raised p-5 shadow-soft">
                <div className="flex items-center gap-2 text-2xs text-ink-3">
                  <span className="tag">{a.kind}</span>
                  <span className="flex-1" />
                  {a.renewsAt &&
                    (isPast(a.renewsAt) ? (
                      <span className="num text-err">过期于 {until(a.renewsAt)}</span>
                    ) : (
                      <span className={clsx("num", new Date(a.renewsAt).getTime() - Date.now() < 30 * 86_400_000 && "text-warn")}>续期于 {until(a.renewsAt)}</span>
                    ))}
                </div>
                <p className="mt-2 text-md font-medium text-ink">{a.name}</p>
                <p className="truncate font-mono text-xs text-ink-2">{a.identifier}</p>
                {a.notes && <p className="mt-2 line-clamp-2 text-xs text-ink-3">{a.notes}</p>}
                <div className="mt-auto pt-3">
                  {a.secretRefs.map((r) => (
                    <span key={r} className="mb-1 mr-1 inline-flex items-center gap-1 rounded-sm bg-ink/[0.05] px-1.5 py-0.5 font-mono text-2xs text-ink-2">
                      <KeyRound className="h-3 w-3 text-ink-3" />
                      {r}
                    </span>
                  ))}
                  <p className="mt-1 text-2xs text-ink-3">
                    {a.steward && <>负责人 {a.steward} · </>}{ago(a.updatedAt)}更新
                  </p>
                </div>
              </article>
            ))}
          </div>
        )}
      </section>

      <section>
        <SectionTitle aside={`${data.outbox.filter((o) => o.status === "pending").length} 条待发`}>发件箱</SectionTitle>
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

      <section>
        <SectionTitle aside={data.specialists.length}>专家</SectionTitle>
        {data.specialists.length === 0 ? (
          <Empty compact icon={<Bot />} title="暂无专家">
            Lucia 可以把专门的工作交给拥有自己工具和模型的专家。
          </Empty>
        ) : (
          <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
            {data.specialists.map((s) => (
              <article key={s.name} className="rounded-lg border bg-raised p-5 shadow-soft">
                <div className="flex items-center gap-2">
                  <span className="grid h-8 w-8 place-items-center rounded-md bg-worker/10 text-worker">
                    <Bot className="h-4 w-4" />
                  </span>
                  <div className="min-w-0">
                    <p className="truncate text-sm font-medium text-ink">{s.name}</p>
                    <p className="text-2xs text-ink-3">
                      {s.kind}
                      {s.domain && ` · ${s.domain}`}
                    </p>
                  </div>
                </div>
                <p className="mt-3 text-sm text-ink-2">{s.description}</p>
                <div className="mt-3 flex flex-wrap gap-1">
                  {s.model && <span className="tag font-mono">{s.model}</span>}
                  {s.tools.map((t) => (
                    <span key={t} className="tag font-mono">
                      {t}
                    </span>
                  ))}
                </div>
              </article>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}
