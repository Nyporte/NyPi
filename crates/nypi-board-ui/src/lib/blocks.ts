// Markdown being written, cut into its blocks so a reply that grows parses only its last block
// again: the blocks before it are finished and keep what they drew (Markdown.tsx, StreamingMarkdown).

/** Markdown being written, in its blocks: split after each blank line outside a code fence, each
 * with where it starts. A block is parsed alone, so only the one being written is parsed again. */
export function blocksOf(text: string): { at: number; text: string }[] {
  const cuts = [0];
  let fence: string | null = null;
  let at = 0;
  let blank = false;
  for (const line of text.split("\n")) {
    const next = at + line.length + 1;
    const marker = /^\s{0,3}(`{3,}|~{3,})/.exec(line)?.[1];
    if (fence === null && blank && line.trim() !== "" && at > 0) cuts.push(at);
    if (marker && (fence === null || (marker[0] === fence[0] && marker.length >= fence.length))) {
      fence = fence === null ? marker : null;
    }
    blank = fence === null && line.trim() === "";
    at = next;
  }
  return cuts.map((cut, i) => ({ at: cut, text: text.slice(cut, cuts[i + 1] ?? text.length) })).filter((b) => b.text);
}
