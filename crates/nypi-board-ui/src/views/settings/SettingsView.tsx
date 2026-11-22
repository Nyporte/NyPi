// Settings (`/settings`, decision D106): the model and thinking level each part of Lucia runs on,
// and every prompt she reads, editable with ⌘S, the built-in text one click away, and Restore
// default asked twice. A change applies from the next turn, planning step, or task.
import clsx from "clsx";
import { ChevronRight, Cpu, RotateCcw } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { act } from "@/api/client";
import type { ModelChoice, ModelSetting, PromptSetting, SettingsView as SettingsData } from "@/api/types";
import { useApi } from "@/lib/useApi";
import { byProvider, modelLabel, offered } from "@/lib/models";
import { Reveal } from "@/components/detail/parts";
import { Button, CopyButton, ErrorNote, PageHead, Skeleton, TwoStepButton } from "@/components/ui";
import { Link } from "react-router-dom";

function ModelSlot({ setting, catalog, levels, all, reload }: { setting: ModelSetting; catalog: ModelChoice[]; levels: string[]; all: boolean; reload: () => void }) {
  const [busy, setBusy] = useState(false);
  const chosen = setting.model ?? null;
  const groups = byProvider(offered(catalog, all, chosen));
  const now = chosen ?? (setting.fallback ? `Same as ${setting.fallback}` : "None chosen");
  const choose = async (value: string) => {
    setBusy(true);
    await act({ action: "setModel", key: setting.key, model: value || null }, { done: "Saved: applies from the next turn" });
    setBusy(false);
    reload();
  };
  const think = async (level: string) => {
    if (!setting.thinkingKey) return;
    setBusy(true);
    await act({ action: "setThinking", key: setting.thinkingKey, level }, { done: "Saved" });
    setBusy(false);
    reload();
  };
  return (
    <article className={clsx("flex flex-col rounded-[16px] border bg-raised p-5 shadow-soft transition-opacity", busy && "opacity-70")}>
      <div className="flex items-start justify-between gap-3">
        <h3 className="display text-[18px]">{setting.title}</h3>
        <code className="mt-1 max-w-[50%] truncate rounded-[6px] bg-ink/[0.05] px-1.5 py-0.5 text-[11px] text-ink-2" title={setting.key}>
          {now}
        </code>
      </div>
      <p className="mt-1.5 text-sm text-ink-2">{setting.about}</p>
      <div className="mt-auto flex flex-wrap gap-3 pt-4">
        <label className="min-w-[200px] flex-[3]">
          <span className="text-2xs font-medium text-ink-3">Model</span>
          <select className="field mt-1 text-sm" value={chosen ?? ""} disabled={busy} onChange={(e) => choose(e.target.value)}>
            {setting.fallback ? <option value="">Same as {setting.fallback}</option> : !chosen && <option value="" disabled>Choose a model</option>}
            {groups.map(([provider, models]) => (
              <optgroup key={provider} label={provider}>
                {models.map((m) => (
                  <option key={m.reference} value={m.reference}>
                    {modelLabel(m)}
                  </option>
                ))}
              </optgroup>
            ))}
          </select>
        </label>
        {setting.thinkingKey && (
          <label className="min-w-[120px] flex-1">
            <span className="text-2xs font-medium text-ink-3">Thinking</span>
            <select className="field mt-1 text-sm" value={setting.thinking ?? ""} disabled={busy} onChange={(e) => think(e.target.value)}>
              {levels.map((l) => (
                <option key={l} value={l}>
                  {l}
                </option>
              ))}
            </select>
          </label>
        )}
      </div>
    </article>
  );
}

function Prompt({ prompt, open, onToggle, reload }: { prompt: PromptSetting; open: boolean; onToggle: () => void; reload: () => void }) {
  const [draft, setDraft] = useState(prompt.text);
  const [busy, setBusy] = useState(false);
  const [builtin, setBuiltin] = useState(false);
  useEffect(() => setDraft(prompt.text), [prompt.text]);
  const changed = draft !== prompt.text;
  const save = async () => {
    if (!changed || busy) return;
    setBusy(true);
    await act({ action: "savePrompt", name: prompt.name, text: draft }, { done: "Saved: applies the next time it is read" });
    setBusy(false);
    reload();
  };
  const rows = Math.min(28, Math.max(8, draft.split("\n").length + 1));
  const ph = prompt.placeholders ?? [];
  return (
    <li className={clsx("rounded-[14px] border bg-raised transition-shadow", open && "shadow-lift")}>
      <button type="button" className="flex w-full items-center gap-3 px-5 py-3.5 text-left" onClick={onToggle} aria-expanded={open}>
        <ChevronRight className={clsx("h-4 w-4 shrink-0 text-ink-3 transition-transform duration-200", open && "rotate-90")} />
        <span className="text-[14.5px] font-medium text-ink">{prompt.title}</span>
        {prompt.edited && <span className="tag tag-accent">Edited</span>}
        {changed && <span className="tag tag-warn">Unsaved</span>}
        <span className="flex-1" />
        <span className="hidden truncate text-xs text-ink-3 md:block">{prompt.reads}</span>
      </button>
      <Reveal open={open}>
        <div className="border-t px-5 pb-5 pt-4">
          <p className="mb-3 text-xs text-ink-3">
            <span className="font-mono">{prompt.name}</span> · read by {prompt.reads}
            {ph.length > 0 && <> · {ph.join(" and ")} {ph.length === 1 ? "is" : "are"} filled in where it is used</>}
          </p>
          <div className={clsx("grid gap-3", builtin && "lg:grid-cols-2")}>
            <textarea
              value={draft}
              rows={rows}
              spellCheck={false}
              aria-label={`The ${prompt.name} prompt`}
              disabled={busy}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
                  e.preventDefault();
                  void save();
                }
              }}
              className="code-surface w-full resize-y px-4 py-3 text-[12.5px] leading-[1.65] text-ink outline-none focus:border-accent/40 focus:shadow-[0_0_0_3px_rgb(var(--accent)/0.1)]"
            />
            {builtin && (
              <div className="code-surface max-h-[640px] overflow-auto whitespace-pre-wrap bg-sunken/60 px-4 py-3 text-[12.5px] leading-[1.65] text-ink-2">
                <p className="mb-2 font-sans text-2xs font-medium text-ink-3">Built-in text</p>
                {prompt.builtin}
              </div>
            )}
          </div>
          <div className="mt-3 flex flex-wrap items-center gap-2">
            <Button size="sm" variant="primary" onClick={save} disabled={!changed || busy}>
              Save
            </Button>
            <Button size="sm" onClick={() => setDraft(prompt.text)} disabled={!changed || busy}>
              Undo changes
            </Button>
            <Button size="sm" variant="quiet" onClick={() => setBuiltin((b) => !b)} aria-pressed={builtin}>
              {builtin ? "Hide the built-in text" : "Show the built-in text"}
            </Button>
            <CopyButton text={draft} />
            <span className="hidden text-2xs text-ink-3 md:inline">
              <span className="kbd">⌘S</span> save
            </span>
            <span className="flex-1" />
            {prompt.edited && (
              <TwoStepButton size="sm" icon={<RotateCcw className="h-3 w-3" />} armedLabel="Restore default?" disabled={busy} onConfirm={async () => {
                setBusy(true);
                await act({ action: "resetPrompt", name: prompt.name }, { done: "Restored the built-in text" });
                setBusy(false);
                reload();
              }}>
                Restore default
              </TwoStepButton>
            )}
          </div>
        </div>
      </Reveal>
    </li>
  );
}

export function SettingsView() {
  const { data, error, reload } = useApi<SettingsData>("/api/settings");
  const [all, setAll] = useState(false);
  const [open, setOpen] = useState<string | null>(null);
  const keyed = useMemo(() => data?.catalog.filter((m) => m.ready).length ?? 0, [data]);
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <PageHead title="Settings" lede="The models Lucia's parts run on, and what each is told. A change applies from the next turn, planning step, or task; whatever is under way finishes as it began." />
      <div className="mx-auto max-w-[1100px] px-6 pb-20 pt-8 md:px-10">
        {error ? (
          <ErrorNote error={error} onRetry={reload} />
        ) : !data ? (
          <Skeleton lines={8} />
        ) : (
          <>
            <section>
              <div className="mb-4 flex flex-wrap items-end justify-between gap-3">
                <div>
                  <h2 className="display text-[22px]">Models</h2>
                  <p className="num mt-0.5 text-xs text-ink-3">
                    {keyed} of {data.catalog.length} models have a key
                  </p>
                </div>
                <label className="inline-flex cursor-pointer items-center gap-2 text-sm text-ink-2">
                  <input type="checkbox" className="h-4 w-4 accent-[rgb(var(--accent))]" checked={all} onChange={(e) => setAll(e.target.checked)} />
                  Show models without a key
                </label>
              </div>
              <div className="grid gap-3 md:grid-cols-2">
                {data.models.map((m) => (
                  <ModelSlot key={m.key} setting={m} catalog={data.catalog} levels={data.levels} all={all} reload={reload} />
                ))}
              </div>
            </section>
            <section className="mt-14">
              <h2 className="display text-[22px]">Prompts</h2>
              <p className="mb-4 mt-0.5 text-xs text-ink-3">Each is read where it is used, so an edit applies the next time it is read.</p>
              <ul className="space-y-2">
                {data.prompts.map((p) => (
                  <Prompt key={p.name} prompt={p} open={open === p.name} onToggle={() => setOpen(open === p.name ? null : p.name)} reload={reload} />
                ))}
              </ul>
            </section>
            <section className="mt-14 flex items-center gap-3 rounded-[14px] border border-dashed px-5 py-4 text-sm text-ink-2 md:hidden">
              <Cpu className="h-4 w-4 text-ink-3" />
              <span className="flex-1">Economics, tools, devices, and the System Map</span>
              <Link to="/health" className="link text-sm">
                Health
              </Link>
            </section>
          </>
        )}
      </div>
    </div>
  );
}
