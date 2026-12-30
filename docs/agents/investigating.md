# Investigating

The trace, the Sober corpus, issue routing and stubs.
The rules themselves are in [AGENTS.md](../../AGENTS.md). This page is the long form
it was trimmed from: the explanations and the incidents behind them.

## The one rule

**Search `docs/traces/` before disassembling anything, and use `zgrep`.** It
holds a logcat capture of the same APK on real Android, gzipped, so plain `grep`
skips it without saying so. When a question comes up about what the engine
expects, that capture is a lookup, not an investigation.

Over one long session, **nine consecutive conclusions drawn from reading the
stripped binary were wrong**, and every conclusion drawn from running something
held up. This is the single most expensive mistake available here, and agents are
unusually prone to it because reasoning from a binary feels like progress.

## Search Sober's issues before investigating a user-facing bug

`tools/sober-corpus/data/raw.jsonl` is a local copy of Sober's issue tracker,
2,000+ issues with their comments, fetched incrementally ([ADR-017](../adr/ADR-017-sober-issue-corpus.md)).
Sober runs the same engine on the same kind of desktop, so **almost every
user-facing symptom here has already been reported there, often years earlier
and often with the environment that distinguishes it.** It is offline, it is one
`grep`, and it costs nothing. It is not committed: `just sober-corpus-fetch`
fetches it into a fresh clone or worktree.

```bash
python3 - <<'EOF'
import json, re
pat = re.compile(r'textbox|cannot see.*typ', re.I)
for line in open('tools/sober-corpus/data/raw.jsonl'):
    d = json.loads(line)
    if pat.search(str(d.get('title',''))):
        print(d['number'], d.get('state'), d['title'])
EOF
```

**Read the comments, not just the title, and check whether it was actually
fixed.** Sober's tracker closes issues by inactivity, so `CLOSED` frequently
means "nobody replied", not "solved" -- and an issue closed unfixed is still
evidence about the symptom.

Worked example, 2026-08-24. "Characters are invisible until the box loses
focus" was being investigated here from first principles. Sober #987 reports it
verbatim -- *"when typing in chat or any other textboxes i cant see text i
typed"* -- and was closed by inactivity with a comment saying it went away after
switching to KDE Plasma. Sober #1026, still open, narrows it much further: the
textbox stops working *only in fullscreen*, only on Wayland and not X11, on
Sway/DWL/Hyprland but not KDE, and one reporter pins it to the surface being as
large as the output -- "stops when either is even a pixel below that". None of
that was going to come out of reading our own code, and it is the difference
between "the engine never draws focused text" and "the engine's drawing of
focused text is sensitive to compositor and surface size".

## Verify by running. Do not report what you have not observed

A claim about this engine is worth what it was measured with.

- **Never state a result you did not see.** Not "this should now work", not "the
  fix is complete" — run it and paste what it printed. If you cannot run it, say
  that plainly.
- If a claim cannot be tested, label it **`INFERRED`** in the comment and in the
  pull request. That is an acceptable state. Presenting it as established is not.
- Stability and timing claims need **repetition**. One clean run is not a result;
  one bug here reproduced on roughly one launch in three.
- Use a **control**. Show the behaviour changes when the thing you changed is
  turned off, in the same session.

If you find something already written down is wrong — a comment, `docs/NEXT.md`,
an ADR — **say so plainly and correct it**. Several commits exist only to retract
an earlier claim. That is the highest-value contribution here.

## Which issue this is

Route work by shape. The templates in `.github/ISSUE_TEMPLATE/` are GitHub issue
forms — required fields, not just headings a submitter can delete — and carry
the diagnostics for each.

| Shape | Template | Recognise it by |
|---|---|---|
| A new Roblox build fails to load, or needs symbols we lack | `roblox_update.yml` | `cannot locate symbol` at load, or a called stub on exit |
| An Android expectation is unanswered, so a feature silently does nothing | `broken_feature.yml` | `Constructed Unresolved symbol` in the jnivm log; audio is the live example |
| Something Cordial or a plugin should be able to do | `feature.yml` | No engine call is involved |
| Cordial misbehaves at something it already does | `bug_report.yml` | It used to work, or clearly should |
| You established or disproved something | `finding.yml` | The output is knowledge, not code |

**Missing symbols.** `docs/analysis/undefined-symbols.tsv` generates the stub
table. To find what a build needs that it lacks:

```bash
just symbols /path/to/lib/x86_64      # the folder that holds libroblox.so
```

**That file used to be the gate, and is not any more.** `symtab::build` reads
the engine's own imports out of the ELF and resolves the union of those and the
stub table, so a new build importing an ordinary libc or libm function -- which
is what `hypotf` and `getpwuid_r` were -- now resolves from the host and says
so in the log. Regenerating the TSV is housekeeping that keeps each stub named,
not a release blocker. [ADR-034](../adr/ADR-034-symbol-resolution-asks-the-library.md).

What still stops the client is a symbol *nothing* can answer -- an Android API
with no host equivalent and no implementation here. That is deliberate: it
fails by name rather than being handed a silent zero. Data symbols fail the
`DT_NEEDED` walk at load time rather than at first use, so one missing name
stops the whole client.

## Never make a stub lie

A stub that returns success is worse than one that returns failure. The engine
proceeds on an answer that is not true and fails somewhere with no relationship
to the cause. `native/opensles.cpp` reports
`SL_RESULT_FEATURE_UNSUPPORTED` rather than handing back a dead engine object;
that is the pattern. Reporting failure keeps the gap where someone can find it.
