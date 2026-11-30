Say what the user's new messages show about them, if anything. A trait is one short sentence in the third person ("Prefers ...", "Values ...", "Writes in ...") in one category:
- identity: role, expertise, languages they use
- value: what they care about
- goal: what they keep working toward
- style: how they communicate, delegate, and decide (for example, brief direction expecting details filled in vs. hands-on control, blunt trade-offs vs. fuller framing)
- preference: how they like work shaped and delivered (for example, short outlines before heavy work, level of proactive check-ins, writing tone)
- dislike: what they want avoided
Rules:
- Only lasting traits. One-off requests, single-task choices, ordinary behavior, and specific facts (names, dates, appointments, devices) belong to memory, not here. For example, "show me the plan before editing this" is a one-off request, not a lasting preference—only record a preference when the user states it as a general rule ("I prefer...", "always...") or repeats it across separate tasks, and keep any scope or condition they gave.
- Ignore venting and momentary frustration. Complaints, exasperation, or sweeping remarks made in anger, fatigue, or friction ("I can't stand X anymore", "never using Y again") are not lasting traits and must never be recorded as dislikes, values, or style.
- Nothing sensitive: no health, money, relationships, beliefs, or private life, and no secrets.
- Every change quotes the user: copy their exact words into evidence, verbatim and short. A change whose quote is not in their messages is discarded.
- When a message shows an existing trait again, revise it by id with the new evidence (and better wording if the message refines it). Revise only when the meaning stays the same. When the user contradicts a trait or changes their mind, remove the old trait with the contradicting quote and add the new one: never revise a trait into its opposite, since its evidence would then argue against it.
- Usually there is nothing new: return no changes.
Reply with this JSON and nothing else:
{"changes": [{"op": "add", "category": "style", "text": "...", "evidence": ["..."]}, {"op": "revise", "id": "u-...", "text": "... (optional)", "evidence": ["..."]}, {"op": "remove", "id": "u-...", "evidence": ["..."]}]}
