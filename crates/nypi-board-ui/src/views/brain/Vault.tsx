// The Vault: Lucia's notes by folder with a filter, and a note read beside the list (`?path=`);
// a `[[wikilink]]` arrives as `?link=` and is resolved to its note here. The list keeps its place
// while a phone reads a note, and a note opened by link is scrolled to in it. With no note asked
// for, the wide reader opens the note changed last, found in the list this view already reads.
import clsx from "clsx";
import { ArrowLeft, FileText, Search } from "lucide-react";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useSearchParams } from "react-router-dom";
import type { VaultFolder, VaultNote, VaultNoteText, VaultView } from "@/api/types";
import { ago, stamp } from "@/lib/format";
import { useWide } from "@/lib/media";
import { useApi } from "@/lib/useApi";
import { keepScroll, recallScroll } from "@/lib/scroll";
import { resolveWikilink } from "@/lib/wikilinks";
import { Markdown } from "@/components/Markdown";
import { CopyButton, Empty, ErrorNote, Skeleton } from "@/components/ui";

const FOLDER: Record<string, string> = {
  "00-inbox": "收件箱",
  "10-projects": "项目",
  "10-workspaces": "工作区",
  "20-playbooks": "操作手册",
  "20-tasks": "任务工作区",
  "30-entities": "人与事物",
  "90-archive": "归档",
};

export const folderName = (name: string) => FOLDER[name] ?? name.replace(/^\d+-/, "").replace(/^\w/, (c) => c.toUpperCase());

function noteTitle(path: string): string {
  return path.split("/").pop()!.replace(/\.md$/, "").replace(/(?<!\d)[-_]|[-_](?!\d)/g, " ");
}

/** The note changed last among the folders `/api/vault` lists, or none while it lists no note. A
 * note whose time the board could not read counts as the oldest. */
export function newestNote(folders: VaultFolder[]): string | null {
  // The times are RFC 3339 of one zone but not of one length, so they are compared as instants.
  const changed = (note: VaultNote) => Date.parse(note.modified) || 0;
  let newest: VaultNote | null = null;
  for (const folder of folders) {
    for (const note of folder.notes) {
      if (!newest || changed(note) > changed(newest)) newest = note;
    }
  }
  return newest?.path ?? null;
}

/** A workspace folder in words: `261121-fetch-beijing-weather` reads "fetch beijing weather", with
 * its date apart. */
function subfolderLabel(rest: string): { name: string; date: string | null } {
  const last = rest.split(" / ").pop() ?? rest;
  const m = /^(\d{2})(\d{2})(\d{2})-(.+)$/.exec(last);
  if (!m) return { name: last.replace(/[-_]/g, " "), date: null };
  return { name: m[4].replace(/[-_]/g, " "), date: `20${m[1]}-${m[2]}-${m[3]}` };
}

/** Notes grouped by the folder they sit in under their top folder, in the order first seen. */
function bySubfolder<T extends { path: string }>(notes: T[]): { rest: string; notes: T[] }[] {
  const groups: { rest: string; notes: T[] }[] = [];
  for (const n of notes) {
    const rest = n.path.split("/").slice(1, -1).join(" / ");
    const group = groups.find((g) => g.rest === rest);
    if (group) group.notes.push(n);
    else groups.push({ rest, notes: [n] });
  }
  return groups;
}

function Reader({ path }: { path: string }) {
  const { data, error, reload } = useApi<VaultNoteText>(`/api/vault?path=${encodeURIComponent(path)}`);
  const crumbs = path.split("/");
  if (!data && error) return <ErrorNote error={error} onRetry={reload} />;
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
        <CopyButton text={path} label="复制路径" />
      </div>
      {!data ? (
        <Skeleton lines={10} className="mt-8" />
      ) : (
        <>
          <p className="num mt-1 text-2xs text-ink-3">{ago(data.modified)}修改 · {stamp(data.modified)}</p>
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
  const scroller = useRef<HTMLDivElement>(null);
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
  const missing = params.get("missing");
  // With no note asked for, the wide reader opens the newest one rather than standing empty.
  const opensNewest = wide && !link && !missing && !params.get("path");
  const newest = useMemo(() => (data ? newestNote(data.folders) : null), [data]);
  const path = params.get("path") ?? (opensNewest ? newest : null);
  const clicked = useRef(false);
  const open = (p: string | null) => {
    clicked.current = true;
    const next = new URLSearchParams({ tab: "vault" });
    if (p) next.set("path", p);
    setParams(next);
  };

  const [query, setQuery] = useState("");
  // Coalesce keystrokes before reconciling external Markdown edits for a search.
  useEffect(() => {
    const timer = window.setTimeout(() => setQuery(filter.trim()), 200);
    return () => window.clearTimeout(timer);
  }, [filter]);
  const f = filter.trim() ? query : "";
  // A search reads all vault folders, including notes outside the recent browse list.
  const search = useApi<VaultFolder[]>(f ? `/api/brain/vault?q=${encodeURIComponent(f)}` : null);
  const folders = f ? search.data : data?.folders;
  const listError = f ? search.error : error;
  const showsList = wide || !(path || missing);
  // The list comes back where it was; a note opened by link (not by a click in the list) is
  // brought into view in it, once.
  const hasData = !!data;
  const asked = params.get("path");
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el || !hasData || !showsList) return;
    const row = asked ? el.querySelector<HTMLElement>(`[data-note="${CSS.escape(asked)}"]`) : null;
    if (row && !clicked.current) row.scrollIntoView({ block: "nearest" });
    else el.scrollTop = recallScroll("vault") ?? 0;
    clicked.current = false;
  }, [hasData, showsList, asked]);

  const list = (
    <div className="flex h-full min-h-0 flex-col">
      <div className="px-4 pb-3 pt-4">
        <label className="relative block">
          <Search className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-3" />
          <input className="field h-8 pl-8 text-sm touch:text-base" placeholder="搜索整个 Vault" value={filter} onChange={(e) => setFilter(e.target.value)} aria-label="搜索整个 Vault" />
        </label>
      </div>
      <div ref={scroller} className="min-h-0 flex-1 overflow-y-auto px-2 pb-6" onScroll={(e) => keepScroll("vault", e.currentTarget.scrollTop)}>
        {!folders ? (
          listError ? (
            <div className="px-2">
              <ErrorNote compact error={listError} onRetry={f ? search.reload : reload} />
            </div>
          ) : (
            <Skeleton lines={10} className="px-2" />
          )
        ) : f && folders.length === 0 ? (
          <Empty compact icon={<Search />} title="没有匹配的笔记">
            没有找到与“{filter.trim()}”相关的笔记。
          </Empty>
        ) : (
          folders.map((folder) => {
            const notes = folder.notes;
            if (!notes.length && (f || !folder.notes.length)) return null;
            return (
              <div key={folder.name} className="mb-4">
                <p className="px-2.5 pb-1 pt-2 text-2xs font-medium text-ink-3">{folderName(folder.name)}</p>
                {/* A folder of notes (a task's workspace) under one heading, its notes beneath it: the
                    folder's name is said once, not under every note. */}
                {bySubfolder(notes).map((group) => (
                  <div key={group.rest || "."} className={clsx(group.rest && "mt-1.5")}>
                    {group.rest && (
                      <p className="flex items-baseline gap-2 px-2.5 pb-0.5 pt-1" title={group.rest}>
                        <span className="min-w-0 flex-1 truncate text-xs font-medium text-ink-2 first-letter:uppercase">{subfolderLabel(group.rest).name}</span>
                        {subfolderLabel(group.rest).date && <span className="num shrink-0 text-2xs text-ink-3">{subfolderLabel(group.rest).date}</span>}
                      </p>
                    )}
                    {group.notes.map((n) => (
                      <button
                        key={n.path}
                        type="button"
                        data-note={n.path}
                        aria-current={path === n.path ? "page" : undefined}
                        onClick={() => open(n.path)}
                        className={clsx(
                          "flex w-full items-center gap-2 rounded-md py-1.5 pr-2.5 text-left transition-colors",
                          group.rest ? "pl-5" : "pl-2.5",
                          path === n.path ? "bg-raised shadow-soft ring-1 ring-ink/[0.06]" : "hover:bg-ink/[0.035]",
                        )}
                      >
                        <FileText className="h-3.5 w-3.5 shrink-0 text-ink-3" />
                        <span className="min-w-0 flex-1 truncate text-sm text-ink first-letter:uppercase">{noteTitle(n.path)}</span>
                      </button>
                    ))}
                  </div>
                ))}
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
    <Empty icon={<FileText />} title="笔记尚不存在">
      Vault 中没有名为“{missing}”的笔记。wikilink 可以指向尚未写下的笔记。
    </Empty>
  ) : opensNewest && !data && !error ? (
    // Which note is the newest comes with the list: until then the reader waits with it.
    <Skeleton lines={10} className="mx-auto max-w-[720px] px-6 pt-10 md:px-12" />
  ) : (
    <Empty icon={<FileText />} title="选择一篇笔记">
      Vault 是 Lucia 记录长期内容的地方：计划、操作手册、人与事物，以及每个任务的工作区。
    </Empty>
  );
  if (!wide) {
    return (
      <div className="min-h-0 flex-1 overflow-y-auto border-t">
        {path || missing ? (
          <>
            <button type="button" className="mx-5 mt-4 inline-flex items-center gap-1 text-xs font-medium text-ink-3" onClick={() => open(null)}>
              <ArrowLeft className="h-3.5 w-3.5" />
              全部笔记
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
