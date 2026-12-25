// The two questions the rest of the tree asks the AAudio bridge, so that
// `audio_classes.cpp`, in a different static library, need not pull in the
// AAudio ABI. `aaudio.cpp` is the one reader of `CORDIAL_AUDIO`.

#pragma once

#ifdef __cplusplus
extern "C" {
#endif

/// Non-zero when `CORDIAL_AUDIO` selected an AAudio mode, the refuse control
/// included, since it is only a control if FMOD takes the same route. **AAudio
/// is the default**; `CORDIAL_AUDIO=java` makes this zero.
int cordial_audio_backend_is_aaudio(void);

/// Forces the selection and its log line now, so the backend is announced at
/// startup and not when the engine first touches audio.
void cordial_audio_backend_announce(void);

#ifdef __cplusplus
} // extern "C"
#endif
