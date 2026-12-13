// Markdown being written, cut into its blocks so a reply that grows parses only its last block
// again: the blocks before it are finished and keep what they drew (Markdown.tsx, StreamingMarkdown).
// The text is read a line at a time by its line breaks, never split into an array of lines, and a
// `BlockScanner` given the same reply again only reads what was added since: a finished line is read
// once, however many frames the reply streams for.

/** One block of the text, with where it starts. */
export interface Block {
  at: number;
  text: string;
}

const FENCE = /^\s{0,3}(`{3,}|~{3,})/;

/** Reads Markdown a whole line at a time, keeping where each block starts. What it has read of whole
 * lines is final (a line, once ended, never changes what came before it); the last line, still being
 * written, is looked at anew each time and never kept. */
export class BlockScanner {
  /** The text the state below was read from. */
  private text = "";
  /** Where each block starts, among the whole lines read. */
  private cuts: number[] = [0];
  /** The marker of the code fence open after the whole lines, if one is. */
  private fence: string | null = null;
  /** Whether the last whole line read was blank outside a fence. */
  private blank = false;
  /** Where the next line to read starts: just after the last line break read. */
  private at = 0;
  /** The finished blocks, kept as the very objects returned before. */
  private settled: Block[] = [];

  /** The blocks of `text`: read on from where the last call stopped when `text` goes on from the
   * text it was given, from the top otherwise. */
  blocks(text: string): Block[] {
    if (text.length < this.text.length || !text.startsWith(this.text)) this.reset();
    this.text = text;
    let end = text.indexOf("\n", this.at);
    while (end !== -1) {
      this.line(text.slice(this.at, end), this.at);
      this.at = end + 1;
      end = text.indexOf("\n", this.at);
    }
    // Whole blocks so far: each from one cut to the next, made once and kept.
    for (let i = this.settled.length; i < this.cuts.length - 1; i++) this.settled.push({ at: this.cuts[i], text: text.slice(this.cuts[i], this.cuts[i + 1]) });
    // The line being written may begin a block of its own: after a blank line, outside a fence.
    let last = this.cuts[this.cuts.length - 1];
    const tail = text.slice(this.at);
    const blocks = this.settled.slice();
    if (this.fence === null && this.blank && this.at > 0 && tail.trim() !== "") {
      blocks.push({ at: last, text: text.slice(last, this.at) });
      last = this.at;
    }
    if (last < text.length) blocks.push({ at: last, text: text.slice(last) });
    return blocks;
  }

  private reset() {
    this.text = "";
    this.cuts = [0];
    this.fence = null;
    this.blank = false;
    this.at = 0;
    this.settled = [];
  }

  /** One whole line, starting at `at`. */
  private line(line: string, at: number) {
    const marker = FENCE.exec(line)?.[1];
    if (this.fence === null && this.blank && line.trim() !== "" && at > 0) this.cuts.push(at);
    if (marker && (this.fence === null || (marker[0] === this.fence[0] && marker.length >= this.fence.length))) {
      this.fence = this.fence === null ? marker : null;
    }
    this.blank = this.fence === null && line.trim() === "";
  }
}

/** Markdown being written, in its blocks: split after each blank line outside a code fence, each
 * with where it starts. A block is parsed alone, so only the one being written is parsed again. */
export function blocksOf(text: string): Block[] {
  return new BlockScanner().blocks(text);
}
