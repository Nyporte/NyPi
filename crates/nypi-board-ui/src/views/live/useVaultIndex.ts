// The vault's goals and notes for the composer's `@` menu and place picker (decision D144): read
// from `/api/vault` only once one of them opens, never as the page loads, and kept for a minute, so
// typing after an `@` or opening the picker again reads nothing. A failed read leaves both to what
// the board's snapshot already has (`now`), and is tried again on the next opening.
import { useEffect, useState } from "react";
import { get } from "@/api/client";
import type { VaultView } from "@/api/types";

const FRESH_MS = 60_000;

let kept: { at: number; view: VaultView } | null = null;
let reading: Promise<VaultView | null> | null = null;

function fresh(): VaultView | null {
  return kept && Date.now() - kept.at < FRESH_MS ? kept.view : null;
}

function readOnce(): Promise<VaultView | null> {
  reading ??= get<VaultView>("/api/vault")
    .then((view) => {
      kept = { at: Date.now(), view };
      return view;
    })
    .catch(() => null)
    .finally(() => {
      reading = null;
    });
  return reading;
}

/** The vault as last read, read again when `wanted` and older than a minute. */
export function useVaultIndex(wanted: boolean): VaultView | null {
  const [view, setView] = useState<VaultView | null>(() => kept?.view ?? null);
  useEffect(() => {
    if (!wanted) return;
    const known = fresh();
    if (known) {
      setView(known);
      return;
    }
    let live = true;
    void readOnce().then((read) => {
      if (live && read) setView(read);
    });
    return () => {
      live = false;
    };
  }, [wanted]);
  return view;
}
