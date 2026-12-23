/**
 * The Discord side: open the thread, say what happened, relay the comment.
 *
 * **There is no gateway connection and no privileged intent.** Everything
 * arrives as an interaction over HTTP, which has a consequence worth stating
 * because it shaped the design: the bridge cannot read ordinary messages, so a
 * reply typed into a thread does not become an issue comment on its own.
 * Commenting is a button, which opens a modal.
 *
 * That is not a limitation grudgingly accepted. Reading every message would
 * need the Message Content intent -- privileged, and it means ingesting a
 * channel's whole conversation to catch the parts meant for the tracker. The
 * button costs one click and keeps an issue thread free of "lol" and "same
 * here". The relay in the other direction, GitHub to Discord, is a webhook and
 * needs no intent either.
 */

import { send } from "./resilient.ts";

import { IS_COMPONENTS_V2 } from "./components.ts";

const API = "https://discord.com/api/v10";

export const EPHEMERAL = 1 << 6;

export const InteractionType = {
  PING: 1,
  APPLICATION_COMMAND: 2,
  MESSAGE_COMPONENT: 3,
  MODAL_SUBMIT: 5,
} as const;

export const ResponseType = {
  PONG: 1,
  MESSAGE: 4,
  DEFERRED_MESSAGE: 5,
  MODAL: 9,
} as const;

export class Discord {
  #token: string;
  #applicationId: string;

  constructor(token: string, applicationId: string) {
    this.#token = token;
    this.#applicationId = applicationId;
  }

  /**
   * `idempotent` says whether an *unknown* outcome may be repeated -- see
   * `resilient.ts`. Posting a message is not: a lost response would double the
   * message. Rate limits are retried either way, which is the case that
   * actually happens, since the bridge makes three or four Discord calls per
   * submission and two reporters at once is enough to meet one.
   */
  async #call(
    method: string,
    path: string,
    body?: unknown,
    idempotent = false,
  ): Promise<Response> {
    const response = await send(
      () =>
        fetch(`${API}${path}`, {
          method,
          headers: {
            "authorization": `Bot ${this.#token}`,
            "content-type": "application/json",
            "user-agent": "cordial-issue-bridge",
          },
          body: body === undefined ? undefined : JSON.stringify(body),
        }),
      `${method} ${path}`,
      { idempotent },
    );
    if (!response.ok) {
      throw new Error(
        `${method} ${path}: Discord answered ${response.status} ${await response.text()}`,
      );
    }
    return response;
  }

  /**
   * Open a thread for an issue, in a forum channel or an ordinary one.
   *
   * The two need different requests -- a forum post carries its opening
   * message in the same call, a text-channel thread is created empty and
   * posted into afterwards -- and which one a channel is cannot be known
   * without asking. Rather than an operator flag that is wrong on the day it
   * matters, this tries the forum shape and falls back. The cost is one
   * rejected request on a text channel; the benefit is one less thing to
   * configure incorrectly.
   */
  async openThread(
    channelId: string,
    name: string,
    opening: unknown[],
  ): Promise<string> {
    // The opening post is Components V2 and carries the controls itself, so
    // they are in the first message rather than a second one below it -- a
    // forum post's starter message takes components when it is created with
    // the thread, and a text-channel thread's is posted here anyway.
    // The title in it is anybody's text, so it may not ping, as in `postComponents`.
    const message = {
      components: opening,
      flags: IS_COMPONENTS_V2,
      allowed_mentions: { parse: [] },
    };
    try {
      const forum = await this.#call("POST", `/channels/${channelId}/threads`, {
        name,
        message,
      });
      return (await forum.json()).id;
    } catch {
      const thread = await this.#call("POST", `/channels/${channelId}/threads`, {
        name,
        type: 11,
        auto_archive_duration: 10080,
      });
      const id = (await thread.json()).id;
      await this.postComponents(id, opening);
      return id;
    }
  }

  /**
   * A channel's name, which is how a thread says which issue it belongs to.
   *
   * `openThread` names every thread `#<number> <title>`, so the pairing can be
   * read back without touching a single message -- no Message Content intent,
   * and nothing to go stale if somebody edits the opening post.
   */
  async channelName(channelId: string): Promise<string> {
    const response = await this.#call("GET", `/channels/${channelId}`, undefined, true);
    return (await response.json()).name ?? "";
  }

  /**
   * Archive or unarchive a thread.
   *
   * **Archived, never locked.** A locked thread can only be reopened by a
   * moderator, which would strand the reporter the close button exists to
   * serve; an archived one comes back the moment anybody posts in it. Closing
   * an issue should tidy the thread away, not seal it.
   */
  /**
   * The thread for issue or PR `number`, found by its name.
   *
   * **Why by name and not by a marker.** Every thread the bridge opens is named
   * `#<number> <title>`, and for issues the pairing is also written into the
   * issue body as a hidden comment -- free to read, because GitHub's webhook
   * payload already carries the body, though `isIssueThread` checks it before
   * it is used. A pull request the bridge did not create
   * has no such marker, and putting one there would mean editing a
   * contributor's description: visible in their edit history, for a machine's
   * bookkeeping. Searching Discord costs a request and touches nobody's PR.
   *
   * Active threads first, then the archived page, because a closed PR's thread
   * is archived and a later comment on it still has to land somewhere.
   */
  async findThreadByNumber(channelId: string, number: number): Promise<string | null> {
    const prefix = `#${number} `;
    const named = (list: unknown): string | null => {
      const threads = (list as { threads?: { id: string; name?: string; parent_id?: string }[] })
        ?.threads ?? [];
      const hit = threads.find((t) =>
        (t.parent_id === undefined || t.parent_id === channelId) &&
        typeof t.name === "string" && t.name.startsWith(prefix)
      );
      return hit?.id ?? null;
    };

    const guild = await this.#guildOf(channelId);
    if (guild) {
      const active = await this.#call("GET", `/guilds/${guild}/threads/active`, undefined, true);
      const hit = named(await active.json());
      if (hit) return hit;
    }
    const archived = await this.#call(
      "GET",
      `/channels/${channelId}/threads/archived/public?limit=100`,
      undefined,
      true,
    );
    return named(await archived.json());
  }

  /**
   * Whether `threadId` really is the thread for issue `number`.
   *
   * The id comes from a comment in the issue body, and anybody can type one
   * into an issue of their own, naming any channel the bot can reach. So it is
   * a claim until Discord confirms it: a thread under the report channel, named
   * for this issue. Trusting issues the App authored would not do, because the
   * App writes a Discord reporter's answers above its own marker and the first
   * match wins.
   */
  async isIssueThread(
    threadId: string,
    channelId: string,
    number: number | undefined,
  ): Promise<boolean> {
    const response = await this.#call("GET", `/channels/${threadId}`, undefined, true);
    const thread = (await response.json()) as { name?: string; parent_id?: string };
    const ok = thread.parent_id === channelId && !!thread.name?.startsWith(`#${number} `);
    if (!ok) console.error(`marker for #${number} names ${threadId}, which is not its thread`);
    return ok;
  }

  /**
   * The guild a channel belongs to, asked once and remembered.
   *
   * Active threads are listed per guild rather than per channel, and the
   * bridge is configured with channel ids only. One lookup per process; on a
   * Worker that means one per isolate, which is the right amount of caching
   * for a value that cannot change for a given channel.
   */
  async #guildOf(channelId: string): Promise<string | null> {
    if (this.#guild !== undefined) return this.#guild;
    try {
      const channel = await this.#call("GET", `/channels/${channelId}`, undefined, true);
      this.#guild = ((await channel.json()) as { guild_id?: string }).guild_id ?? null;
    } catch {
      // Not fatal: the archived page below is still searchable without it.
      this.#guild = null;
    }
    return this.#guild;
  }

  #guild: string | null | undefined;

  async setArchived(threadId: string, archived: boolean): Promise<void> {
    await this.#call("PATCH", `/channels/${threadId}`, { archived }, true);
  }

  /**
   * Rename a thread, so an edited title is not left behind in the sidebar.
   *
   * The name must keep its `#<number> ` prefix: `findThreadByNumber` and the
   * context-menu command both recover the issue from it.
   */
  async renameThread(threadId: string, name: string): Promise<void> {
    await this.#call("PATCH", `/channels/${threadId}`, { name }, true);
  }

  /**
   * **No `IS_COMPONENTS_V2` flag here, and that is the point.**
   *
   * It was set alongside `content`, and Discord refuses the combination
   * outright:
   *
   *     MESSAGE_CANNOT_USE_LEGACY_FIELDS_WITH_COMPONENTS_V2
   *     The 'content' field cannot be used when using MessageFlags.IS_COMPONENTS_V2
   *
   * The flag opts a message *out* of the classic shape entirely -- text has to
   * become a Text Display component too -- and the bridge wants the classic
   * shape: some words with a row of buttons under them. The flag sat unnoticed
   * because nothing passed components until the thread controls did, and then
   * every thread failed to open while the issue was filed anyway.
   */
  /** Plain text, the classic shape. Used where there is nothing to lay out. */
  async post(channelId: string, content: string): Promise<void> {
    await this.#call("POST", `/channels/${channelId}/messages`, {
      content,
      allowed_mentions: { parse: [] },
    });
  }

  /**
   * A Components V2 message.
   *
   * Separate from {@link post} rather than an optional argument, because the
   * two are mutually exclusive at the API and a single method that took both
   * would let a caller build the combination Discord refuses.
   */
  async postComponents(channelId: string, components: unknown[]): Promise<void> {
    await this.#call("POST", `/channels/${channelId}/messages`, {
      components,
      flags: IS_COMPONENTS_V2,
      allowed_mentions: { parse: [] },
    });
  }

  /** Replace the deferred reply to an interaction. */
  async editOriginal(interactionToken: string, body: unknown): Promise<void> {
    // Idempotent: a PATCH replaces the message, so a repeat cannot double
    // anything -- and this is the call that decides whether the reporter sees
    // an answer at all, so it is the one most worth retrying.
    await this.#call(
      "PATCH",
      `/webhooks/${this.#applicationId}/${interactionToken}/messages/@original`,
      body,
      true,
    );
  }
}

/**
 * Pull the answers out of a modal submission.
 *
 * Modal payloads nest: every input sits inside a `Label`, and Discord may wrap
 * things again in future without asking. So this walks the tree for anything
 * carrying a `custom_id` and a value rather than assuming a depth -- a
 * hand-unrolled two-level read is the kind of thing that works until the day
 * the platform adds a container.
 */
export function modalValues(data: unknown): Record<string, string> {
  const found: Record<string, string> = {};
  const walk = (node: unknown): void => {
    if (Array.isArray(node)) {
      for (const child of node) walk(child);
      return;
    }
    if (!node || typeof node !== "object") return;
    const record = node as Record<string, unknown>;
    const id = typeof record.custom_id === "string" ? record.custom_id : null;
    if (id) {
      if (typeof record.value === "string") found[id] = record.value;
      else if (Array.isArray(record.values)) found[id] = record.values.join(", ");
    }
    for (const value of Object.values(record)) {
      if (value && typeof value === "object") walk(value);
    }
  };
  walk(data);
  return found;
}

/**
 * The values of every multi-select in a modal submission, as arrays.
 *
 * `modalValues` flattens a select's choices into one comma-joined string, which
 * is right for a form's single dropdown and wrong for GitHub labels: a label
 * name may itself contain a comma, and splitting the joined text would turn one
 * label into two that do not exist.
 */
export function modalSelections(data: unknown): Record<string, string[]> {
  const found: Record<string, string[]> = {};
  const walk = (node: unknown): void => {
    if (Array.isArray(node)) {
      for (const child of node) walk(child);
      return;
    }
    if (!node || typeof node !== "object") return;
    const record = node as Record<string, unknown>;
    if (typeof record.custom_id === "string" && Array.isArray(record.values)) {
      found[record.custom_id] = record.values.filter((v): v is string => typeof v === "string");
    }
    for (const value of Object.values(record)) {
      if (value && typeof value === "object") walk(value);
    }
  };
  walk(data);
  return found;
}
