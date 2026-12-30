# Writing comments, commits and documentation

The incidents behind [AGENTS.md](../../AGENTS.md#style)'s writing rules.

## Commits

Messages were once long on purpose. Nobody scrolls a git log to find a decision,
and somebody about to contradict one looks in `docs/adr/`. If a change needs more
than a few lines to justify it, write the ADR and link it.

A commit that quotes what somebody typed in chat makes a private exchange a
permanent public record, and reads as though the transcript were the evidence.
"The status never advanced past the launch event, because `client.ready` does not
always arrive" says everything a quote would and still reads in a year.

## Why documentation moves with the code

A user who has to ask in Discord has found a documentation bug. Left for a
follow-up, documentation does not happen.

- Two people asked where to find plugins, an hour apart. There was an installer, a
  registry format and three plugins, and the README had no plugins section. One
  guessed the archive was a `.tar.gz`; it is a `.tar.zst` and nothing said so.
- The commit that renamed the first-run button to "Download Roblox" left the
  README offering "Download it for me".
- A guide told users to `mkdir` and `tar -xf` where Settings has a file picker.
- A header said the audio backend was announced at startup when nothing announced
  it, and a user spent an evening unable to tell whether their setting was read.
  `NOTICE` listed one third-party component of four.
- A commit listed `CORDIAL_AUDIO_HOST=oss` as verified. It was true of the selector
  called directly and false of the client, where the selector never ran.

## Pages on the docs site

Pages listed in `docs/docs.json` are plain Markdown that must read well on GitHub.
`tools/docs-site/build.py` translates:

- `> [!NOTE]`/`[!TIP]`/`[!WARNING]`/`[!CAUTION]`/`[!IMPORTANT]` callouts
- `<details><summary>` for an accordion
- `<!-- steps -->`/`<!-- tabs -->` regions, one heading per step or tab
- `<!-- cards -->` around a `- [Title](page.md): text` list
- the page's `#` heading plus `<!-- description: ... -->` and `<!-- icon: ... -->`
  for frontmatter

Keep links relative with `.md`. A published page must parse as MDX: a
`<placeholder>` or a `{` goes in backticks that open and close on the same line,
and code blocks are fenced, not indented. CI runs `mint validate` and
`mint broken-links` on changes to `docs/`.

## The README and release notes

The README reached 1,250 lines on 2026-09-13 and the feedback was that it was far
too long and should be a short description, how to install, and an FAQ. The same
day the README and release notes drew the complaint that nobody had read them
before shipping: length is most of what makes writing read as generated, and a
reader deciding whether to bother does not want it exhaustive.

A release whose notes read as an account of the work was reported from outside as
nothing a user could act on. Notes that list only what was added are an
advertisement: somebody installing a client that can freeze should hear it from
the notes first.
