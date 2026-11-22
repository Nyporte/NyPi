// Keyboard rules shared by every input that sends on Enter.
import type { KeyboardEvent } from "react";

/** An Enter that belongs to an input method choosing a word (pinyin, kana) must never send. */
export function isComposing(e: KeyboardEvent): boolean {
  return e.nativeEvent.isComposing || e.keyCode === 229;
}

/** Enter without Shift, outside composition: the sending key. */
export function isSendKey(e: KeyboardEvent): boolean {
  return e.key === "Enter" && !e.shiftKey && !isComposing(e);
}
