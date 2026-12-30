# Writing comments, commits and documentation

Why the writing rules are what they are.
The rules themselves are in [AGENTS.md](../../AGENTS.md). This page is the long form
it was trimmed from: the explanations and the incidents behind them.

## Style

Read the surrounding file before writing. This codebase has a consistent voice
and matching it is not optional.

- British-ish prose. No emoji in code or comments. No bullet-list comment blocks.
- **Commit messages are short. A subject line and a few lines of body.** Say
  what changed, what you measured, and what is still unverified -- then stop.
  **They used to be long here on purpose and that was wrong.** The reasoning,
  the control, the alternatives considered and the history belong in an ADR,
  where somebody about to contradict the decision will actually find them. A
  git log nobody scrolls is not a decision record; `docs/adr/` is. If a change
  needs more than a few lines to justify, that is the signal to write the ADR
  and link it from the commit, not to write the ADR *in* the commit.
- **Do not paste the conversation into them.** A commit that quotes what
  somebody typed in chat -- "reported as \"its stuck on starting up\"" -- turns
  a private exchange into a permanent public record, and it reads as though the
  transcript were the evidence. It is not: the evidence is the measurement.
  Write the *fact*: which symptom, on what, and what the run showed. "The status
  never advanced past the launch event, because `client.ready` does not always
  arrive" says everything the quote did and stands on its own to somebody
  reading the log in a year. Same for screenshots, chat handles and anything
  else that only exists because of how the work happened to be requested.
- Prefer correcting a stale comment over leaving it. A comment that lies costs
  more than no comment.

## Documentation is part of the change, not after it

**A user who has to ask in Discord is a documentation bug, and it is the kind
this project keeps shipping.** On 2026-08-28 two people asked, an hour apart,
where to find plugins and how to install one. Cordial had shipped a plugin
system, an installer, a signature-checked registry format, a permission model
and three working plugins -- and the README had no plugins section at all. The
only writing on the subject was `plugins/README.md`, which is addressed to
somebody authoring one.

The same day, one of them guessed the archive was a `.tar.gz`. It is a
`.tar.zst`, and nothing anywhere said so. They would have got a confusing
failure from a reasonable guess.

So:

- **If a change makes a document wrong, fix it in the same change.** Not in a
  follow-up, which is where documentation goes to not happen. The commit that
  renamed the first-run button to "Download Roblox" left the README offering
  "Download it for me" -- a control the user could not find, which is worse than
  saying nothing.
- **Document what exists, never what is planned.** A README describing an
  unshipped feature costs a reader an evening and costs the project their
  opinion of it. Where something genuinely does not exist, say so plainly:
  "there is a registry format and no populated registry to point you at" is a
  useful sentence and an honest one.
- **Check the claim against the thing, not against your memory of it.** A guide
  written here told users to `mkdir` and `tar --zstd -xf` when Settings has a
  file picker that does it -- teaching the hard path as the real one. One look
  at the settings window would have caught it.
- **The same rule as comments, one level up.** `pipewire_backend.h` said the
  audio backend was "announced at startup" when nothing announced anything, and
  a user spent an evening unable to tell whether their setting had been read.
  `android_classes.cpp` said the class had fourteen fields when the dex declares
  fifteen. `NOTICE` promised a list of third-party software and gave one entry
  of four, two of which are statically linked into every binary shipped.
- **A commit message is documentation and inherits the rule about unobserved
  results.** `35f38f9` listed "`CORDIAL_AUDIO_HOST=oss` selects it" among its
  verified claims. It was true of the selector, measured by calling the selector
  directly, and false of the client, where three gates meant the selector never
  ran. That is the broken instrument this file opens with, in prose.

Where the user-facing writing lives, and who it is for:

| | For |
|---|---|
| `README.md` | Somebody deciding whether to install it, and then installing it |
| `docs/plugin-api.md`, `plugins/README.md` | Somebody writing a plugin |
| `docs/adr/` | Somebody about to contradict a decision |
| `docs/analysis/`, `docs/NEXT.md` | Somebody continuing an investigation |
| Release notes in `docs/releases/` | Somebody who just installed it and hit something |

**`docs/` is also the docs site.** The pages `docs/docs.json` lists are
published by Mintlify, from a `mintlify` branch the `Docs site` workflow
generates; never edit that branch. Internal notes stay off the site through
`docs/.mintignore`. Write plain Markdown that reads well on GitHub, and get
Mintlify's components from syntax GitHub already renders, which
`tools/docs-site/build.py` translates: `> [!NOTE]`/`[!TIP]`/`[!WARNING]`/
`[!CAUTION]`/`[!IMPORTANT]` callouts, `<details><summary>` for an accordion,
`<!-- steps -->`/`<!-- tabs -->` regions with one heading per step or tab,
`<!-- cards -->` around a `- [Title](page.md): text` list, and the page's `#`
heading plus `<!-- description: ... -->` and `<!-- icon: ... -->` for its
frontmatter. Keep links relative with `.md`. A published page must still parse
as MDX: a `<placeholder>` or a `{` goes in backticks that open and close on the
same line, and code blocks are fenced, not indented. CI runs `mint validate` and
`mint broken-links` on every change to `docs/`.

**A user page says what to do; the ADR says why.** Every published guide page
leads with what the feature does and how to use it, then what is broken. Use
the components where they help the reader: steps for a procedure, tabs for
per-install or per-distribution variants, a callout for the one thing that
will bite, `<details>` for a full variable list or troubleshooting. Reasoning,
history, how something was measured and retractions do not go on that page:
add them to the ADR they belong to and link it in one line ("Why:
[ADR-0NN](adr/...)"). Anything the reader acts on stays on the page: commands,
paths, Settings labels, and `INFERRED` where a claim is not measured.
[`docs/plugins-overview.md`](../plugins-overview.md) is the model.

**The README has a length ceiling, and it is the one document here that
does.** It is read by somebody deciding whether to install Cordial and then
installing it, and nobody in that state reads twelve hundred lines. It reached
1,250 on 2026-09-13 and the feedback was "the readme is waay too long. it
should just be a short description, how to install, faq, etc." -- which is the
correct table of contents. Everything else has somewhere better to live: what
changed belongs in `docs/releases/`, an investigation in `docs/analysis/`, a
feature's fine print in its own page under `docs/`. **When you add to the
README, say what changed in one or two lines and link out.** If the thing you
want to explain needs a paragraph, it needs a file.

**The same failure has a second half: this project's writing reads as
generated, and readers notice.** The complaint on the same day was not that AI
wrote the code -- it was that the README and the release notes look like nobody
read them before shipping. Length is most of that tell. Exhaustiveness is not
thoroughness in a document whose reader is deciding whether to bother.

**Release notes say what is broken.** Every set here does, about a third of the
way down, because somebody installing a client that freezes on a signed-in
profile deserves to know before they meet it rather than after. A release note
that only lists what was added is an advertisement.

**And a release note is not a report to the maintainer.** It is addressed to
somebody who just installed this version, so it says what they can now do and
what will still bite them. Prose about what was fixed, how it was diagnosed and
what the commit did is the commit message's job, or an ADR's -- put it there.
`CHANGELOG.md` stops at 0.6.0 and is kept as history. That distinction was
reported from outside on 2026-09-13, of a release whose notes read as an account
of the work rather than as anything a user could act on.
