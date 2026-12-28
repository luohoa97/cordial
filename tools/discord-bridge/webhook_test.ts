import { assert, assertEquals, assertFalse, assertStringIncludes } from "jsr:@std/assert@^1.0.8";
import { openingFor, relayFor, verifyGitHubSignature } from "./webhook.ts";
import { build } from "./main.ts";

const SECRET = "not-the-real-one";

async function sign(body: string): Promise<string> {
  const key = await crypto.subtle.importKey(
    "raw",
    new TextEncoder().encode(SECRET),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const mac = new Uint8Array(await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(body)));
  return "sha256=" + [...mac].map((b) => b.toString(16).padStart(2, "0")).join("");
}

Deno.test("a webhook GitHub signed verifies, and nothing else does", async () => {
  const body = '{"action":"created"}';
  assert(await verifyGitHubSignature(SECRET, await sign(body), body));
  assertFalse(await verifyGitHubSignature(SECRET, await sign(body), body + " "));
  assertFalse(await verifyGitHubSignature("another secret", await sign(body), body));
  for (const bad of [null, "", "sha1=abc", "sha256=zz", "sha256=" + "a".repeat(63)]) {
    assertFalse(await verifyGitHubSignature(SECRET, bad, body), `${bad} must be refused`);
  }
});

const paired = {
  action: "created",
  issue: { number: 7, body: "text\n<!-- cordial-bridge thread=555 -->" },
  comment: { body: "Fixed in 0.13.2.", user: { login: "maintainer" }, html_url: "https://x/1" },
};

Deno.test("a real comment on a paired issue relays to its thread", () => {
  const relay = relayFor(paired, "cordial-bridge");
  assert(relay);
  assertEquals(relay.threadId, "555");
  assertStringIncludes(relay.content, "maintainer");
  assertStringIncludes(relay.content, "Fixed in 0.13.2.");
});

Deno.test("the bridge's own comment does not come back round", () => {
  // The loop this cuts is real: a Discord user's comment is posted by the App,
  // arrives here as an event, and would be echoed into the thread it came from.
  for (const login of ["cordial-bridge", "cordial-bridge[bot]"]) {
    assertEquals(
      relayFor({ ...paired, comment: { ...paired.comment, user: { login } } }, "cordial-bridge"),
      null,
      `${login} must not be relayed`,
    );
  }
});

Deno.test("events that are not a new comment on a paired issue are ignored", () => {
  assertEquals(relayFor({ ...paired, action: "edited" }, "bridge"), null);
  const relay = relayFor({ ...paired, issue: { number: 7, body: "no marker" } }, "bridge");
  assertEquals([relay?.threadId, relay?.number], [undefined, 7]);
  assertEquals(
    relayFor({ ...paired, comment: { ...paired.comment, body: "   " } }, "bridge"),
    null,
  );
  assertEquals(relayFor({}, "bridge"), null);
});

Deno.test("a very long comment is trimmed, because the issue is where it lives", () => {
  const relay = relayFor(
    { ...paired, comment: { ...paired.comment, body: "y".repeat(5000) } },
    "bridge",
  )!;
  assert(relay.content.length < 2000, `${relay.content.length} characters`);
  assertStringIncludes(relay.content, "…");
});

const closedEvent = {
  action: "closed",
  issue: {
    number: 7,
    body: "text\n<!-- cordial-bridge thread=555 reporter=42 -->",
    html_url: "https://github.com/o/r/issues/7",
    state_reason: "completed",
  },
  sender: { login: "maintainer" },
};

Deno.test("a close on GitHub reaches the thread and archives it", () => {
  const relay = relayFor(closedEvent, "cordial-bridge", "issues");
  assert(relay);
  assertEquals(relay.threadId, "555");
  assertEquals(relay.archive, true, "the thread follows the issue");
  assertStringIncludes(relay.content, "maintainer");
  assertStringIncludes(relay.content, "closed as completed");
});

Deno.test("closing as not planned reads differently from fixing it", () => {
  // The two are different facts and the thread should not blur them: one
  // invites "actually it is still happening", the other invites "that is
  // wrong".
  const relay = relayFor(
    { ...closedEvent, issue: { ...closedEvent.issue, state_reason: "not_planned" } },
    "cordial-bridge",
    "issues",
  )!;
  assertStringIncludes(relay.content, "closed #7");
  assert(!relay.content.includes("completed"), relay.content);
});

Deno.test("a reopen brings the thread back rather than archiving it", () => {
  const relay = relayFor(
    { ...closedEvent, action: "reopened" },
    "cordial-bridge",
    "issues",
  )!;
  assertEquals(relay.archive, false);
  assertStringIncludes(relay.content, "reopened #7");
});

Deno.test("the bridge's own close does not come back round", () => {
  // Closing from the Discord button already posts in the thread; relaying the
  // webhook it causes would say it twice.
  for (const login of ["cordial-bridge", "cordial-bridge[bot]"]) {
    assertEquals(
      relayFor({ ...closedEvent, sender: { login } }, "cordial-bridge", "issues"),
      null,
      `${login} must not be relayed`,
    );
  }
});

Deno.test("an issue opened on GitHub is looked up by number when it closes", () => {
  const relay = relayFor(
    { ...closedEvent, issue: { number: 7, body: "no marker" } },
    "b",
    "issues",
  );
  assertEquals([relay?.threadId, relay?.number, relay?.archive], [undefined, 7, true]);
  assertEquals(relayFor({ ...closedEvent, action: "labeled" }, "b", "issues"), null);
});

Deno.test("a comment event still routes as a comment, not a state change", () => {
  const relay = relayFor(paired, "cordial-bridge", "issue_comment")!;
  assertEquals(relay.archive, undefined, "a comment must not touch the thread's state");
  assertStringIncludes(relay.content, "commented");
});

Deno.test("an issue opened on GitHub asks for a thread, one filed from Discord does not", () => {
  const opened = (login: string) => ({
    action: "opened",
    issue: { number: 7, title: "It broke", html_url: "https://x/7", user: { login } },
    sender: { login },
  });
  assertEquals(openingFor(opened("reporter"), "cordial-bridge", "issues"), {
    number: 7,
    title: "It broke",
    url: "https://x/7",
    author: "reporter",
  });
  assertEquals(openingFor(opened("cordial-bridge[bot]"), "cordial-bridge", "issues"), null);
  assertEquals(openingFor({ ...opened("r"), action: "closed" }, "b", "issues"), null);
});

Deno.test("a pull request is said in its issue's thread and gets none of its own", () => {
  const pr = (action: string, body: string) => ({
    action,
    pull_request: { number: 41, title: "Fix the thing", html_url: "https://x/41", body },
    sender: { login: "contributor" },
  });
  const relay = (action: string, body: string) =>
    relayFor(pr(action, body), "cordial-bridge", "pull_request");
  for (const body of ["Fixes #7", "text\n\nPart of #7.", "closes: #7"]) {
    assertEquals(relay("opened", body)?.number, 7, body);
  }
  assertStringIncludes(relay("opened", "Fixes #7")!.content, "#41");
  assertEquals(relay("opened", "Fixes #7")!.archive, undefined);
  assertEquals(relay("opened", "see #7, prefix #8"), null);
  assertEquals(relay("closed", "Fixes #7"), null);
  assertEquals(openingFor(pr("opened", "Fixes #7"), "cordial-bridge", "pull_request"), null);
  assertEquals(
    relayFor({
      action: "created",
      issue: { number: 41, body: "", pull_request: {} },
      comment: { body: "looks good", user: { login: "reviewer" } },
    }, "cordial-bridge"),
    null,
  );
});

Deno.test("an ordinary issue comment still resolves for free from the body", () => {
  // The regression guard for the change above: an issue's pairing is already
  // in the payload, and must not start costing a Discord lookup.
  const relay = relayFor(paired, "cordial-bridge");
  assert(relay?.threadId, "an issue must still carry its thread id");
  assertFalse(relay!.threadId!.length === 0);
});

/** Every write a signed comment on issue #7 makes, when its marker names `thread`. */
async function writesFor(thread: string): Promise<string[]> {
  const { privateKey } = await crypto.subtle.generateKey(
    {
      name: "RSASSA-PKCS1-v1_5",
      modulusLength: 2048,
      publicExponent: new Uint8Array([1, 0, 1]),
      hash: "SHA-256",
    },
    true,
    ["sign", "verify"],
  );
  const der = new Uint8Array(await crypto.subtle.exportKey("pkcs8", privateKey));
  const serve = await build({
    GITHUB_OWNER: "o",
    GITHUB_REPO: "r",
    GITHUB_APP_ID: "1",
    GITHUB_INSTALLATION_ID: "2",
    GITHUB_APP_PRIVATE_KEY: `-----BEGIN PRIVATE KEY-----\n${
      btoa(String.fromCharCode(...der))
    }\n-----END PRIVATE KEY-----\n`,
    GITHUB_WEBHOOK_SECRET: SECRET,
    DISCORD_BOT_TOKEN: "t",
    DISCORD_APPLICATION_ID: "3",
    DISCORD_THREAD_CHANNEL_ID: "4",
    DISCORD_PUBLIC_KEY: "00".repeat(32),
  });

  const channels: Record<string, { parent_id: string; name: string }> = {
    "555": { parent_id: "4", name: "#7 Black window" },
    "666": { parent_id: "4", name: "#70 Somebody else's" },
    "777": { parent_id: "9", name: "#7 A lookalike elsewhere" },
  };
  const writes: string[] = [];
  const real = globalThis.fetch;
  globalThis.fetch = (input, init) => {
    const path = new URL(String(input)).pathname.replace("/api/v10", "");
    if (init?.method !== "GET") writes.push(`${init?.method} ${path}`);
    const channel = channels[path.split("/")[2]];
    return Promise.resolve(Response.json(channel ?? {}, { status: channel ? 200 : 404 }));
  };
  try {
    const body = JSON.stringify({
      ...paired,
      issue: { number: 7, body: `<!-- cordial-bridge thread=${thread} -->` },
    });
    await serve(
      new Request("https://x/github", {
        method: "POST",
        headers: { "x-hub-signature-256": await sign(body) },
        body,
      }),
    );
  } finally {
    globalThis.fetch = real;
  }
  return writes;
}

Deno.test("a forged marker is refused: nothing is written where it points", async () => {
  // Another issue's thread, a thread outside the report channel, no thread.
  for (const forged of ["666", "777", "888"]) {
    assertEquals(await writesFor(forged), [], forged);
  }
});

Deno.test("a genuine marker is still followed", async () => {
  assertEquals(await writesFor("555"), ["POST /channels/555/messages"]);
});
