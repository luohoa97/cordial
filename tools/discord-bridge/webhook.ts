/**
 * GitHub's side of the relay: a comment on the issue becomes a message in the
 * thread.
 *
 * This direction needs no Discord intent and no state. The webhook payload
 * carries `issue.body`, the thread id is in it, so the pairing is read out of
 * the event itself. It is text anybody can type, so the caller asks Discord
 * whether it is this issue's thread before using it.
 *
 * **The loop has to be cut explicitly.** A comment the bridge posted on behalf
 * of somebody in Discord arrives back here as an `issue_comment` event, and
 * relaying it would put the message in the thread it came from. Comments
 * authored by the App's own bot are therefore dropped -- checked by the
 * sender's login rather than by looking for a marker in the text, because a
 * marker is something a person can type.
 */

/** Constant-time, because a signature check that leaks by timing is not one. */
function sameBytes(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  let difference = 0;
  for (let i = 0; i < a.length; i++) difference |= a[i] ^ b[i];
  return difference === 0;
}

export async function verifyGitHubSignature(
  secret: string,
  header: string | null,
  body: string,
): Promise<boolean> {
  if (!header?.startsWith("sha256=")) return false;
  const expected = header.slice("sha256=".length);
  if (!/^[0-9a-f]{64}$/.test(expected)) return false;

  const key = await crypto.subtle.importKey(
    "raw",
    new TextEncoder().encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const mac = new Uint8Array(
    await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(body)),
  );
  const got = [...mac].map((b) => b.toString(16).padStart(2, "0")).join("");
  return sameBytes(new TextEncoder().encode(got), new TextEncoder().encode(expected));
}

export interface CommentEvent {
  action?: string;
  issue?: {
    number?: number;
    title?: string;
    body?: string | null;
    html_url?: string;
    user?: { login?: string };
    state_reason?: string | null;
    /** Present when the "issue" is really a pull request. */
    pull_request?: unknown;
  };
  /** `pull_request` events carry this instead of `issue`. */
  pull_request?: {
    number?: number;
    title?: string;
    body?: string | null;
    html_url?: string;
    user?: { login?: string };
  };
  comment?: { body?: string; html_url?: string; user?: { login?: string; type?: string } };
  sender?: { login?: string };
}

export interface Relay {
  /**
   * Known only when the pairing was in the issue body. An issue opened on
   * GitHub has no marker there, so the caller resolves
   * [`number`] against Discord instead -- see `Discord.findThreadByNumber`.
   */
  threadId?: string;
  /** The issue this concerns, for that lookup. */
  number?: number;
  content: string;
  /**
   * What the thread should do afterwards: follow the issue closed, or come
   * back open. Undefined leaves it alone, which is right for a comment.
   */
  archive?: boolean;
}

/** The thread id paired to an issue body, or null. */
function threadOf(body: string | null | undefined): string | null {
  return (body ?? "").match(/<!--\s*cordial-bridge\s+thread=(\d{1,32})/)?.[1] ?? null;
}

/**
 * What to post in the thread for this event, or null to ignore it.
 *
 * Pure, so the decisions -- which events relay, which are the bridge's own
 * echo, what an unpaired issue does -- are testable without a network.
 */
export function relayFor(
  event: CommentEvent,
  selfLogin: string,
  eventName = "issue_comment",
): Relay | null {
  if (eventName === "issues") return stateRelay(event, selfLogin);
  if (eventName === "pull_request") return pullRelay(event, selfLogin);
  if (eventName !== "issue_comment") return null;
  if (event.action !== "created") return null;
  const login = event.comment?.user?.login ?? "";
  if (login === selfLogin || login === `${selfLogin}[bot]`) return null;

  // Pull requests have no thread. An issue opened on GitHub has one but carries
  // no marker, so the number is passed on for the caller to resolve.
  if (event.issue?.pull_request !== undefined || !event.issue?.number) return null;

  const text = (event.comment?.body ?? "").trim();
  if (!text) return null;

  // Trimmed rather than split across messages: a long comment belongs on the
  // issue, and the thread's job is to tell the reporter something was said and
  // where to read it.
  const limit = 1500;
  const shown = text.length > limit ? text.slice(0, limit - 1).trimEnd() + "…" : text;
  return {
    threadId: threadOf(event.issue.body) ?? undefined,
    number: event.issue.number,
    content: `**${login}** commented on #${event.issue.number}:\n\n${shown}` +
      (event.comment?.html_url ? `\n\n<${event.comment.html_url}>` : ""),
  };
}

/** The issue a pull request says it is for: "Fixes #7", "Part of #7". */
function linkedIssue(body: string | null | undefined): number | null {
  const linked = /\b(?:fix(?:e[sd])?|close[sd]?|resolve[sd]?|part of):?\s+#(\d{1,9})\b/i;
  const number = (body ?? "").match(linked)?.[1];
  return number ? Number(number) : null;
}

/**
 * A pull request opened for an issue, said in that issue's thread.
 *
 * Pull requests get no thread of their own: the channel is for reports, and
 * review lives on GitHub. Its merge is not relayed, because the issue it
 * closes sends its own event.
 */
function pullRelay(event: CommentEvent, selfLogin: string): Relay | null {
  const pr = event.pull_request;
  if (event.action !== "opened" || !pr?.number) return null;
  const login = event.sender?.login ?? "";
  if (login === selfLogin || login === `${selfLogin}[bot]`) return null;

  const number = linkedIssue(pr.body);
  if (!number) return null;
  return {
    number,
    content: `**${login}** opened pull request #${pr.number} for this: ${pr.title ?? ""}` +
      (pr.html_url ? `\n<${pr.html_url}>` : ""),
  };
}

/**
 * An issue that has just been opened on GitHub, and wants a thread.
 *
 * Separate from [`relayFor`] because there is nothing to relay *to* yet. One
 * filed from Discord is the App's own and already has its thread.
 */
export function openingFor(
  event: CommentEvent,
  selfLogin: string,
  eventName: string,
): { number: number; title: string; url: string; author: string } | null {
  if (eventName !== "issues" || event.action !== "opened") return null;
  const issue = event.issue;
  const author = issue?.user?.login ?? "someone";
  if (!issue?.number || author === selfLogin || author === `${selfLogin}[bot]`) return null;
  return {
    number: issue.number,
    title: issue.title ?? `Issue #${issue.number}`,
    url: issue.html_url ?? "",
    author,
  };
}

/**
 * A close or reopen on GitHub, mirrored into the thread.
 *
 * The maintainer who fixes something works on GitHub, and until this existed
 * the reporter in Discord had no way of learning that their issue was done
 * short of opening the link. The thread follows the issue: archived when it
 * closes, back when it reopens.
 *
 * **The bridge's own state changes are dropped**, because closing from the
 * Discord button already says so in the thread; relaying the webhook it causes
 * would say it twice. Recognised by the sender's login rather than by a marker
 * in the text, since a marker is something a person can type.
 */
function stateRelay(event: CommentEvent, selfLogin: string): Relay | null {
  const open = event.action === "reopened";
  if (event.action !== "closed" && !open) return null;

  const login = event.sender?.login ?? "";
  if (login === selfLogin || login === `${selfLogin}[bot]`) return null;

  const number = event.issue?.number;
  if (!number) return null;
  const fixed = event.issue?.state_reason === "completed";
  const what = open ? "reopened" : fixed ? "closed as completed" : "closed";
  return {
    threadId: threadOf(event.issue?.body) ?? undefined,
    number,
    content: `**${login}** ${what} #${number} on GitHub.` +
      (open
        ? ""
        : fixed
        ? " If it is still happening for you, say so here and it can be reopened."
        : " Say so here if that is wrong.") +
      (event.issue?.html_url ? `\n<${event.issue.html_url}>` : ""),
    archive: !open,
  };
}
