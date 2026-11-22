// The Vault: Lucia's notes by folder with a filter, and a note read beside the list (`?path=`);
// a `[[wikilink]]` arrives as `?link=` and is resolved to its note here.
import clsx from "clsx";
import { ArrowLeft, FileText, Search } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { useSearchParams } from "react-router-dom";
import type { VaultNoteText, VaultView } from "@/api/types";
import { ago, stamp } from "@/lib/format";
import { useWide } from "@/lib/media";
import { useApi } from "@/lib/useApi";
import { resolveWikilink } from "@/lib/wikilinks";
import { useBoard } from "@/store";
import { Markdown } from "@/components/Markdown";
import { CopyButton, Empty, ErrorNote, Skeleton } from "@/components/ui";

const FOLDER: Record<string, string> = {
  "00-inbox": "Inbox",
  "10-projects": "Projects",
  "10-workspaces": "Workspaces",
  "20-playbooks": "Playbooks",
  "20-tasks": "Task workspaces",
  "30-entities": "People and things",
  "90-archive": "Archive",
};

export const folderName = (name: string) => FOLDER[name] ?? name.replace(/^\d+-/, "").replace(/^\w/, (c) => c.toUpperCase());

function noteTitle(path: string): string {
  return path.split("/").pop()!.replace(/\.md$/, "").replace(/(?<!\d)[-_]|[-_](?!\d)/g, " ");
}

function Reader({ path }: { path: string }) {
  const { data, error } = useApi<VaultNoteText>(`/api/vault?path=${encodeURIComponent(path)}`);
  const crumbs = path.split("/");
  if (error) return <ErrorNote error={error} />;
  return (
    <article className="mx-auto max-w-[720px] px-6 pb-20 pt-8 md:px-12">
      <div className="flex items-center gap-2 text-xs text-ink-3">
        <span className="truncate">
          {crumbs.map((c, i) => (
            <span key={i}>
              {i > 0 && <span className="mx-1.5 text-ink/20">/</span>}
              {i === 0 ? folderName(c) : c}
            </span>
          ))}
        </span>
        <span className="flex-1" />
        <CopyButton text={path} label="Copy path" />
      </div>
      {!data ? (
        <Skeleton lines={10} className="mt-8" />
      ) : (
        <>
          <p className="num mt-1 text-2xs text-ink-3">Changed {ago(data.modified)} · {stamp(data.modified)}</p>
          <div className="mt-6">
            <Markdown text={data.text} variant="note" />
          </div>
        </>
      )}
    </article>
  );
}

export function Vault() {
  const { data, error, reload } = useApi<VaultView>("/api/vault");
  const [params, setParams] = useSearchParams();
  const [filter, setFilter] = useState("");
  const wide = useWide();
  const all = useMemo(() => data?.folders.flatMap((f) => f.notes.map((n) => n.path)) ?? [], [data]);
  const link = params.get("link");
  // A wikilink becomes the note it names, once the list is known.
  useEffect(() => {
    if (!link || !data) return;
    const found = resolveWikilink(link, all);
    const next = new URLSearchParams({ tab: "vault" });
    if (found) next.set("path", found);
    else next.set("missing", link);
    setParams(next, { replace: true });
  }, [link, data, all, setParams]);
  const recent = useBoard((s) => s.now?.vault?.[0]?.path ?? null);
  // With no note asked for, the wide reader opens the newest one rather than standing empty.
  const path = params.get("path") ?? (wide && !link && !params.get("missing") ? recent : null);
  const missing = params.get("missing");
  const open = (p: string | null) => {
    const next = new URLSearchParams({ tab: "vault" });
    if (p) next.set("path", p);
    setParams(next);
  };

  if (error) return <ErrorNote error={error} onRetry={reload} />;
  const f = filter.trim().toLowerCase();
  const list = (
    <div className="flex h-full min-h-0 flex-col">
      <div className="px-4 pb-3 pt-4">
        <label className="relative block">
          <Search className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-3" />
          <input className="field h-8 pl-8 text-sm" placeholder="Filter notes" value={filter} onChange={(e) => setFilter(e.target.value)} aria-label="Filter notes" />
        </label>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-6">
        {!data ? (
          <Skeleton lines={10} className="px-2" />
        ) : (
          data.folders.map((folder) => {
            const notes = folder.notes.filter((n) => !f || n.path.toLowerCase().includes(f));
            if (!notes.length && (f || !folder.notes.length)) return null;
            return (
              <div key={folder.name} className="mb-4">
                <p className="px-2.5 pb-1 pt-2 text-2xs font-medium text-ink-3">{folderName(folder.name)}</p>
                {notes.map((n) => {
                  const rest = n.path.split("/").slice(1, -1).join(" / ");
                  return (
                    <button
                      key={n.path}
                      type="button"
                      onClick={() => open(n.path)}
                      className={clsx("flex w-full items-start gap-2 rounded-[9px] px-2.5 py-1.5 text-left transition-colors", path === n.path ? "bg-raised shadow-soft ring-1 ring-ink/[0.06]" : "hover:bg-ink/[0.035]")}
                    >
                      <FileText className="mt-[3px] h-3.5 w-3.5 shrink-0 text-ink-3" />
                      <span className="min-w-0 flex-1">
                        <span className="block truncate text-[13px] text-ink first-letter:uppercase">{noteTitle(n.path)}</span>
                        {rest && <span className="block truncate text-2xs text-ink-3">{rest}</span>}
                      </span>
                    </button>
                  );
                })}
              </div>
            );
          })
        )}
      </div>
    </div>
  );
  const reader = path ? (
    <Reader key={path} path={path} />
  ) : missing ? (
    <Empty icon={<FileText />} title="No such note yet">
      Nothing in the Vault is called “{missing}”. A wikilink can point at a note before it is written.
    </Empty>
  ) : (
    <Empty icon={<FileText />} title="Choose a note">
      The Vault is where Lucia writes what lasts: plans, playbooks, people and things, and each task's workspace.
    </Empty>
  );
  if (!wide) {
    return (
      <div className="min-h-0 flex-1 overflow-y-auto border-t">
        {path || missing ? (
          <>
            <button type="button" className="mx-5 mt-4 inline-flex items-center gap-1 text-xs font-medium text-ink-3" onClick={() => open(null)}>
              <ArrowLeft className="h-3.5 w-3.5" />
              All notes
            </button>
            {reader}
          </>
        ) : (
          list
        )}
      </div>
    );
  }
  return (
    <div className="mt-px flex min-h-0 flex-1 border-t">
      <aside className="w-[300px] shrink-0 border-r bg-canvas/40">{list}</aside>
      <div className="min-w-0 flex-1 overflow-y-auto">{reader}</div>
    </div>
  );
}
