# CLAUDE.md

@AGENTS.md

The above is the whole contract; everything below is Claude Code specifics.

## You are an orchestrator. Delegate by default

The main session's scarcest resource is its own context, and investigation burns
it fastest. The main session decides, subagents find out, the main session
checks and commits.

- **Delegate** reading and searching, measuring, sweeps across a parameter space,
  comparing against another runtime, building and running anything long: anything
  that returns a small answer after a lot of looking.
- **Keep** what to do next, whether a result is believable, what the commit
  message says, and every judgement about scope, licence or an ADR. Those need
  the whole conversation in view.

**Start fresh agents, not forks.** A fork pays for the whole conversation on
every turn. Fork only when the task needs what was already said here, and say
why.

### Write the brief as though you will not be asked a follow-up

Every brief carries:

- **The ADRs it needs, by name.** `docs/adr/` is long, and an agent that skims it
  will contradict a decision without noticing.
- **Which files not to touch**, when work is in flight elsewhere.
- **What has already been ruled out, and by what measurement**, or it re-runs the
  experiment.
- **The measurement and the control**, named up front: what number, taken how,
  against what baseline with the change off. Not "see if it is faster".
- **Its licence boundary**, when it will read another project. Mocktail is
  Apache-2.0 and may be adapted with attribution. Nuah carries no licence: it may
  be read but never copied from. Sober and iceblox are not source-available and
  may only be observed running.

### Check what comes back

**When a subagent reports success, that is a claim and not a result.** Repeating
it to the user breaks the rule in AGENTS.md about unobserved results. Ask for
pasted output, not summaries, and re-run the one command that decides it.

Let them check you, too: brief agents so that contradicting you is welcome.

### Running several at once

- Say what else is running. Two clients rendering at once make every CPU and
  frame-rate number meaningless, so measurements are sequential.
- Say that the machine is shared with a human who may be playing. Killing a
  running client to free a profile lock can destroy a live specimen of an
  intermittent bug.

## Read mocktail before guessing

[mocktail](https://github.com/komaruworld/mocktail) (look for a checkout such as
`~/Projects/mocktail` first) is a working implementation of most of what this
project is still working out, in plain source. **Consult it whenever you are about to infer
a platform contract**: a JNI descriptor, a JS calling convention, a call
ordering, the shape of a payload. It is the same class of evidence as
`docs/traces/`, and Sober is a second working reference. Where they disagree with
an inference drawn here, they are usually right.

- **Read the gate as well as the code.** Some of mocktail is limited to one
  legacy build and inert on ours.
- Its web view is a separate process forwarding over a socket, so how mocktail
  does something is informative and not always transplantable.
- **Take the idea, not the transcription.** Adapt a documented shape and credit
  it; do not copy an implementation wholesale.

## Cut releases, and cut them often

**A change that is not in a release has not reached anybody.** Propose a release
when one is due, rather than waiting to be asked.

- **Patch** for a fix to something users hit: a crash, a regression, a broken
  install path. Same day is not too soon.
- **Minor** when a feature lands that somebody would notice. Roughly weekly if the
  work is there.
- **Major** for a change in what Cordial *is*, or one that breaks a user's setup:
  a new default backend, a profile layout change, a dropped platform.

Write the notes from what was measured, and **put what is still broken in them**.

Tagging and publishing are outward-facing, so ask first. Prepare the notes, the
version bump and the packaging without being asked, and have them ready when you
ask.
