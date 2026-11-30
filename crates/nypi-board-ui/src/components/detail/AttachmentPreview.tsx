// A chip beneath a reply, opened in the drawer (decision D114): a task's report beside its Evidence
// Manifest with its raw tool steps a click away, a vault note as written, what chat looked up, or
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
        <span className="font-medium text-ink-2">Tool steps</span>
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
      <Head label={focus === "report" ? "Report · from the task" : "Evidence · from the task"} title={data ? data.goal || data.prompt || taskId : "…"}>
        {data && <StatusTag status={data.state} />}
        <span className="font-mono">{taskId}</span>
        <span className="flex-1" />
        <OpenLink to={to}>Open task</OpenLink>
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

function NotePreview({ path, label }: { path: string; label: string }) {
  const { data, error, reload } = useApi<VaultNoteText>(`/api/vault?path=${encodeURIComponent(path)}`);
  return (
    <div>
      <Head label="Vault · note" title={label.trim() || basename(path)}>
        <span className="truncate font-mono">{path}</span>
        <span className="flex-1" />
        <OpenLink to={`/brain?tab=vault&path=${encodeURIComponent(path)}`}>Open in Vault</OpenLink>
      </Head>
      <div className="mt-4">
        {error ? (
          <ErrorNote error={error} onRetry={reload} />
        ) : !data ? (
          <Skeleton lines={8} />
        ) : (
          <>
            <p className="num text-2xs text-ink-3">Changed {ago(data.modified)}</p>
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
  const trouble = [attachment.errors > 0 && `${attachment.errors} failed`, attachment.timedOut > 0 && `${attachment.timedOut} timed out`].filter(Boolean).join(", ");
  return (
    <div>
      <Head label="Chat · lookups" title="What Lucia looked up">
        <span className="num">{clock(turn.at)}</span>
        <span>·</span>
        <span>{plural(attachment.count, "lookup")}</span>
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
      <Head label={attachment.artifactKind === "url" ? "Link" : "File"} title={chipLabel(attachment)} />
      <div className="mt-4 flex items-start gap-2 rounded-md border bg-sunken/50 px-3.5 py-2.5">
        <p className="min-w-0 flex-1 break-all font-mono text-xs leading-[1.6] text-ink-2">{attachment.target}</p>
        <CopyButton text={attachment.target} />
      </div>
      <p className="mt-2 text-xs text-ink-3">Named by the Principal in this update. It is shown as given; the board does not open it.</p>
    </div>
  );
}

export function AttachmentPreview({ turn, attachment }: { turn: ChatTurn; attachment: TurnAttachment }) {
  switch (attachment.kind) {
    case "report":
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
