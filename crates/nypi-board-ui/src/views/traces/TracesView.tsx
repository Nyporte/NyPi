// Traces (`/traces`, `/trace/:id`): every piece of work followed across Chat, the Principal, and
// the Workers. The list beside the chosen trace on a wide screen; one at a time on a phone. Raw
// Events, the audit's own record, is the second tab (`?tab=raw`). The chosen trace, the filters,
// the words, and the window all live in the address, so switching tabs, going back on a phone, or
// sharing a link keeps them.
import { Waypoints } from "lucide-react";
import { useLocation, useNavigate, useParams, useSearchParams } from "react-router-dom";
import { useWide } from "@/lib/media";
import { pageParams } from "@/lib/routes";
import { Empty, PageHead, Tabs, type TabDef } from "@/components/ui";
import { RawEvents } from "./RawEvents";
import { TraceDetailPane } from "./TraceDetailPane";
import { TraceList } from "./TraceList";

const TABS: TabDef[] = [
  { id: "traces", label: "Trace" },
  { id: "raw", label: "原始事件" },
];

export function TracesView() {
  const { id } = useParams();
  const [params] = useSearchParams();
  const location = useLocation();
  const navigate = useNavigate();
  const wide = useWide();
  const raw = params.get("tab") === "raw";
  // The tab is one key of the address: the path (the chosen trace) and every filter stay.
  const choose = (tab: string) => {
    const next = pageParams(location.search);
    if (tab === "raw") next.set("tab", "raw");
    else next.delete("tab");
    const s = next.toString();
    navigate({ pathname: location.pathname, search: s ? `?${s}` : "" });
  };
  const header = (
    <PageHead title="Trace" lede="每项工作从起因开始，经 Principal 与 Worker，一直追踪到 Chat 的回复。">
      <Tabs tabs={TABS} current={raw ? "raw" : "traces"} onChange={choose} />
    </PageHead>
  );
  if (raw) {
    return (
      <div className="flex min-h-0 flex-1 flex-col">
        {header}
        <RawEvents />
      </div>
    );
  }
  if (!wide) {
    return (
      <div className="flex min-h-0 flex-1 flex-col">
        {id ? (
          <TraceDetailPane key={id} id={id} />
        ) : (
          <>
            {header}
            <TraceList selected={null} />
          </>
        )}
      </div>
    );
  }
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {header}
      <div className="mt-px flex min-h-0 flex-1 border-t">
        <aside className="w-[340px] shrink-0 border-r bg-canvas/40">
          <TraceList selected={id ?? null} autoSelect />
        </aside>
        <section className="flex min-w-0 flex-1 flex-col">
          {id ? (
            <TraceDetailPane key={id} id={id} />
          ) : (
            <Empty className="my-auto" icon={<Waypoints />} title="选择一条 Trace">
              每条 Trace 记录一项工作：从起因，到 Principal 的激活与 Worker 的任务，直到 Chat 的最终回复。
            </Empty>
          )}
        </section>
      </div>
    </div>
  );
}
