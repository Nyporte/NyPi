// What the Settings page offers for a model slot (decision D106): the models NyPi has a key for
// (all of them when asked), the one chosen even without a key, grouped by provider in order.
import type { ModelChoice } from "@/api/types";

export function offered(catalog: ModelChoice[], all: boolean, chosen: string | null | undefined): ModelChoice[] {
  const list = catalog.filter((m) => all || m.ready || m.reference === chosen);
  if (chosen && !list.some((m) => m.reference === chosen)) {
    list.unshift({ reference: chosen, name: chosen, provider: "unknown", ready: false, reasoning: false, contextWindow: 0 });
  }
  return list;
}

export function byProvider(models: ModelChoice[]): [string, ModelChoice[]][] {
  const groups: [string, ModelChoice[]][] = [];
  for (const m of models) {
    const g = groups.find(([p]) => p === m.provider);
    if (g) g[1].push(m);
    else groups.push([m.provider, [m]]);
  }
  return groups;
}

export function modelLabel(m: ModelChoice): string {
  // Its name alone (the menu groups models by provider, and the card shows the reference).
  let text = m.name || m.reference;
  if (m.provider === "unknown") text += " · not known to NyPi";
  else if (!m.ready) text += " · no key";
  return text;
}
