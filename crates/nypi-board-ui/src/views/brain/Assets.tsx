// Assets: the domains, accounts, and servers Lucia looks after, their secrets only as `cred://`
// handles. The same read also carries the Outbox (shown under Health) and the Specialists (Settings).
import clsx from "clsx";
import { KeyRound, Package } from "lucide-react";
import type { AssetsView } from "@/api/types";
import { ago, isPast, until } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { Empty, ErrorNote, SectionTitle, Skeleton } from "@/components/ui";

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
    </div>
  );
}
