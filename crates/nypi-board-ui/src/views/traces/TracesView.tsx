// Traces (`/traces`, `/trace/:id`): every piece of work followed across Chat, the Principal, and
// the Workers. The list beside the chosen trace on a wide screen; one at a time on a phone. Raw
// Events, the audit's own record, is the second tab.
import { Waypoints } from "lucide-react";
import { useNavigate, useParams, useSearchParams } from "react-router-dom";
import { useWide } from "@/lib/media";
import { Empty } from "@/components/ui";
import { RawEvents } from "./RawEvents";
import { TraceDetailPane } from "./TraceDetailPane";
import { TraceList } from "./TraceList";

export function TracesView() {
  const { id } = useParams();
  const [params] = useSearchParams();
  const navigate = useNavigate();
  const wide = useWide();
  const raw = params.get("tab") === "raw";
  const header = (
    <div className="flex h-[60px] shrink-0 items-center gap-4 border-b px-5 md:px-6">
      <h1 className="display text-[22px]">Traces</h1>
      <span className="flex-1" />
      <div className="segmented">
        <button type="button" aria-pressed={!raw} onClick={() => navigate(id ? `/trace/${encodeURIComponent(id)}` : "/traces")}>
          Traces
        </button>
        <button type="button" aria-pressed={raw} onClick={() => navigate("/traces?tab=raw")}>
          Raw Events
        </button>
      </div>
    </div>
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
    return <div className="flex min-h-0 flex-1 flex-col">{id ? <TraceDetailPane key={id} id={id} /> : (<>{header}<TraceList selected={null} /></>)}</div>;
  }
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {header}
      <div className="flex min-h-0 flex-1">
        <aside className="w-[340px] shrink-0 border-r bg-canvas/40">
          <TraceList selected={id ?? null} autoSelect />
        </aside>
        <section className="flex min-w-0 flex-1 flex-col">
          {id ? (
            <TraceDetailPane key={id} id={id} />
          ) : (
            <Empty className="my-auto" icon={<Waypoints />} title="Choose a trace">
              Each trace follows one piece of work from what began it, through the Principal's activations and the Workers' tasks, to what chat finally said.
            </Empty>
          )}
        </section>
      </div>
    </div>
  );
}
