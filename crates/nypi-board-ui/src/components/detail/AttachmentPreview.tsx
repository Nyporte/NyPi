// A chip beneath a reply, opened in the drawer (decision D114): a task's report beside its 核验记录
// with its raw tool steps a click away, a vault note as written, what chat looked up, or
// a file the Principal named.
import clsx from "clsx";
import { ArrowUpRight, ChevronDown } from "lucide-react";
import { useState } from "react";
import { Link } from "react-router-dom";
import type { ChatTurn, TaskDetail, TurnAttachment, VaultNoteText } from "@/api/types";
import { basename, chipLabel } from "@/lib/attachments";
import { ago, clock, duration, plural } from "@/lib/format";
import { stepRefs } from "@/lib/refs";
import { useApi } from "@/lib/useApi";
import { Markdown } from "../Markdown";
import { CopyButton, ErrorNote, Skeleton, StatusTag } from "../ui";
import { ChatTurnDetail } from "./ChatTurnDetail";
import { Evidence } from "./Evidence";
import { Reveal, ToolRow } from "./parts";

function OpenLink({ to, children }: { to: string; children: React.ReactNode }) {
  return (
    <Link to={to} className="inline-flex shrink-0 items-center gap-0.5 text-xs font-medium text-ink-3 transition-colors hover:text-ink">
      {children}
      <ArrowUpRight className="h-3 w-3" />
    </Link>
  );
}

function Head({ label, title, children }: { label: string; title: string; children?: React.ReactNode }) {
  return (
    <div>
      <p className="label">{label}</p>
      <h2 className="h-pane mt-1.5 break-words">{title}</h2>
      {children && <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-ink-3">{children}</div>}
    </div>
  );
}

function ToolSteps({ task }: { task: TaskDetail }) {
  const [open, setOpen] = useState(false);
  const refs = stepRefs(task.steps);
  const tools = task.steps.map((s, i) => [s, refs[i]] as const).filter(([s]) => s.kind === "tool");
  if (!tools.length) return null;
  return (
    <div className="rounded-md border">
      <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} className="row-hover flex w-full items-center gap-2 px-3 py-2 text-left text-xs">
        <span className="font-medium text-ink-2">工具步骤</span>
        <span className="num text-ink-3">{tools.length}</span>
        <span className="flex-1" />
        <ChevronDown className={clsx("h-3.5 w-3.5 text-ink-3 transition-transform duration-200", open && "rotate-180")} />
      </button>
      <Reveal open={open}>
        <div className="space-y-1.5 border-t p-2">
          {tools.map(([s, ref]) =>
            s.kind === "tool" ? (
              <ToolRow key={s.callId || ref} refId={ref} name={s.name} summary={s.summary} args={s.arguments} output={s.output} ms={s.durationMs} error={s.isError} device={s.device} />
            ) : null,
          )}
        </div>
      </Reveal>
    </div>
  );
}

function TaskPreview({ taskId, focus }: { taskId: string; focus: "report" | "evidence" }) {
  const { data, error, reload } = useApi<TaskDetail>(`/api/task/${encodeURIComponent(taskId)}`);
  const to = `/task/${encodeURIComponent(taskId)}`;
  return (
    <div>
      <Head label={focus === "report" ? "报告 · 来自任务" : "证据 · 来自任务"} title={data ? data.goal || data.prompt || taskId : "…"}>
        {data && <StatusTag status={data.state} />}
        <span className="font-mono">{taskId}</span>
        <span className="flex-1" />
        <OpenLink to={to}>打开任务</OpenLink>
      </Head>
      <div className="mt-4 space-y-4">
        {error ? (
          <ErrorNote error={error} onRetry={reload} />
        ) : !data ? (
          <Skeleton lines={6} />
        ) : (
          <>
            <Evidence
              report={data.report}
              manifest={data.manifest}
              verifiedRefs={data.verifiedRefs ?? []}
              unknownRefs={data.unknownRefs ?? []}
              uncheckedChange={!!data.uncheckedChange}
              stacked
              manifestFirst={focus === "evidence"}
            />
            <ToolSteps task={data} />
          </>
        )}
      </div>
    </div>
  );
}

function NotePreview({ path, label, reportUrl }: { path: string; label: string; reportUrl?: string }) {
  const { data, error, reload } = useApi<VaultNoteText>(reportUrl ?? `/api/vault?path=${encodeURIComponent(path)}`);
  return (
    <div>
      <Head label={reportUrl ? "执行报告" : "Vault · 笔记"} title={label.trim() || basename(path)}>
        <span className="truncate font-mono">{data?.path ?? path}</span>
        <span className="flex-1" />
        {(data?.path || path) && <OpenLink to={`/brain?tab=vault&path=${encodeURIComponent(data?.path ?? path)}`}>在 Vault 中打开</OpenLink>}
      </Head>
      <div className="mt-4">
        {error ? (
          <ErrorNote error={error} onRetry={reload} />
        ) : !data ? (
          <Skeleton lines={8} />
        ) : (
          <>
            <p className="num text-2xs text-ink-3">修改于 {ago(data.modified)}</p>
            <div className="mt-3 rounded-lg border bg-raised px-4 py-4">
              <Markdown text={data.text} variant="note" />
            </div>
          </>
        )}
      </div>
    </div>
  );
}

function LookupsPreview({ turn, attachment }: { turn: ChatTurn; attachment: Extract<TurnAttachment, { kind: "lookups" }> }) {
  const trouble = [attachment.errors > 0 && `${attachment.errors} 次失败`, attachment.timedOut > 0 && `${attachment.timedOut} 次超时`].filter(Boolean).join("，");
  return (
    <div>
      <Head label="Chat · 查询" title="Lucia 查了什么">
        <span className="num">{clock(turn.at)}</span>
        <span>·</span>
        <span>{plural(attachment.count, "次查询")}</span>
        {turn.durationMs > 0 && (
          <>
            <span>·</span>
            <span className="num">{duration(turn.durationMs)}</span>
          </>
        )}
        {trouble && <span className="text-warn">· {trouble}</span>}
      </Head>
      <div className="mt-3 border-t">
        <ChatTurnDetail turn={turn} showReply={false} />
      </div>
    </div>
  );
}

function ArtifactPreview({ attachment }: { attachment: Extract<TurnAttachment, { kind: "artifact" }> }) {
  return (
    <div>
      <Head label={attachment.artifactKind === "url" ? "链接" : "文件"} title={chipLabel(attachment)} />
      <div className="mt-4 flex items-start gap-2 rounded-md border bg-sunken/50 px-3.5 py-2.5">
        <p className="min-w-0 flex-1 break-all font-mono text-xs leading-[1.6] text-ink-2">{attachment.target}</p>
        <CopyButton text={attachment.target} />
      </div>
      <p className="mt-2 text-xs text-ink-3">Principal 在这次更新中提到。按原样显示，看板不会打开它。</p>
    </div>
  );
}

export function AttachmentPreview({ turn, attachment }: { turn: ChatTurn; attachment: TurnAttachment }) {
  switch (attachment.kind) {
    case "report":
      if (attachment.round !== undefined) {
        const url = `/api/task/${encodeURIComponent(attachment.taskId)}/report?round=${attachment.round}`;
        return <NotePreview key={url} path="" label={attachment.title} reportUrl={url} />;
      }
      return <TaskPreview taskId={attachment.taskId} focus="report" />;
    case "evidence":
      return <TaskPreview key={attachment.taskId} taskId={attachment.taskId} focus={attachment.kind} />;
    case "vaultNote":
      return <NotePreview key={attachment.path} path={attachment.path} label={attachment.label} />;
    case "lookups":
      return <LookupsPreview turn={turn} attachment={attachment} />;
    case "artifact":
      return attachment.artifactKind === "vault" ? (
        <NotePreview key={attachment.target} path={attachment.target} label={attachment.label} />
      ) : (
        <ArtifactPreview attachment={attachment} />
      );
  }
}
