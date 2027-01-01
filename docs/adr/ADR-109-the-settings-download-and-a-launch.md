# ADR-109: A launch without Roblox's settings stops before the engine

**Status:** accepted, 2027-01-01.
**Related:** [ADR-075](ADR-075-one-log-filter.md), [`docs/analysis/flag-init.md`](../analysis/flag-init.md)

## Context

Cordial downloads the settings document and hands it to the engine. With no download and no
saved copy it handed over an empty one, and the engine crashed with a SIGTRAP and no mention
of the connection ([#757](https://github.com/luohoa97/cordial/issues/757)).

## Decision

With no saved copy, the download is tried up to three times, with pauses of 1 and 2 seconds.
No new attempt starts after 15 seconds. If none answers, `cordial-run` exits 1 before
`initializeNativeCode`, and the crash page says the settings could not be downloaded and
offers **Try again**.

Starting without flags would be a stub that lies. Stopping with a message is not.

`--client-settings` and the `CORDIAL_NO_BOOTSTRAP` and `CORDIAL_LATE_SETTINGS` controls are
left as they were: they are for someone at a terminal.
