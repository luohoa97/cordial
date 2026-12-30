# Tasks

Open items left from the mocktail audit. The audit itself, with what was done
and ruled out, is in
[docs/analysis/mocktail-backlog.md](docs/analysis/mocktail-backlog.md).
Bugs and requests are on the
[issue tracker](https://github.com/luohoa97/cordial/issues).

All unconfirmed: recorded as open and not re-checked.

- T2: `FStringGraphicsVulkanShaderMTDenyPattern` is not applied ([ADR-046](docs/adr/ADR-046-nvidia-is-gated-on-the-vendor-id.md)).
- T3: texture transcoding for formats the driver refuses.
- T4: ANGLE fallback, deferred until some hardware needs it.
- Camera: the engine's `CameraManager` calls are unanswered.
- Gamepad: button glyphs for some brands.
- U2: a new Roblox build is not validated before adoption, and there is no way back. The last good build must mean the last one that launched, not the last one that downloaded, and a build that failed must not be fetched again.
- C1: a rejected login cookie may still fall back to guest silently.
- C2: whoever implements `pthread_create` must allow for glibc's static TLS eating the requested stack.
- I2: camera sensitivity spikes through a full turn, then settles.
