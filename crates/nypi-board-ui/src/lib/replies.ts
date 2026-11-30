// What a chat reply's text says beyond its words: here, whether it is the harness's note that the
// model failed, so the page can say so plainly instead of showing a provider's raw JSON.

/** A reply that is the harness's note of a failure (`(the chat model failed: …)`, `(the lookup
 * failed: …)`): what failed, and the provider's own message out of its JSON when it has one. */
export function failureOf(reply: string): { what: string; why: string } | null {
  const m = /^\((the chat model|the lookup) failed: ([\s\S]*)\)$/.exec(reply.trim());
  if (!m) return null;
  const detail = m[2].trim();
  const message = /"message"\s*:\s*"((?:[^"\\]|\\.)*)"/.exec(detail)?.[1];
  const status = /HTTP (\d{3})/.exec(detail)?.[1];
  const why = message ? `${status ? `${status}: ` : ""}${message.replace(/\\"/g, '"')}` : detail;
  return { what: m[1] === "the lookup" ? "The lookup failed" : "Chat's model failed", why };
}
