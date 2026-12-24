//! Where the focused TextBox is, and the GTK editor drawn over it.

use std::sync::atomic::Ordering;
use std::sync::Mutex;

use super::WaylandWindow;

/// The editor's rectangle and the name of the source that placed it.
pub(crate) type EditorRect = (f32, f32, f32, f32, &'static str);

/// Where the editor was last actually put, for anything outside the pump that
/// needs to know -- which today is the development control surface.
///
/// Published rather than recomputed because the answer is not derivable from
/// outside: `focused_textbox_info` is the engine's *volunteered* spec, and for
/// the search modal that is legitimately `0x0` for about a second while the
/// editor sits correctly on the box from a polled answer. A test that read the
/// spec would conclude the editor was nowhere, which is what happened on
/// 2026-08-25 before this existed.
pub(crate) static LAST_EDITOR_RECT: Mutex<Option<EditorRect>> = Mutex::new(None);

/// Which source put the editor where it is.
///
/// Three, not two, because the middle one is the difference between a smooth
/// focus and a visible flinch. See [`WaylandWindow::resolve_textbox_geometry`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Placed {
    /// The engine said where this box is, and it is there.
    Engine,
    /// The engine has not said yet, so the editor is being held where the last
    /// box was until it does.
    Carried,
    /// Nothing has ever said, so the editor is in a bar Cordial positions.
    Fallback,
}

impl Placed {
    /// For the log, where a sentence reads better than a word.
    fn source(self) -> &'static str {
        match self {
            Placed::Engine => "engine geometry",
            Placed::Carried => "the previous box, while this one lays out",
            Placed::Fallback => "fallback bar",
        }
    }

    /// For the control socket, whose replies are whitespace-separated fields
    /// and cannot carry a sentence.
    fn token(self) -> &'static str {
        match self {
            Placed::Engine => "engine",
            Placed::Carried => "carried",
            Placed::Fallback => "fallback",
        }
    }
}

/// The last placement the engine actually vouched for, and when.
///
/// Kept so a focus whose geometry has not arrived yet has somewhere better to
/// put the editor than the bottom of the window. See
/// [`WaylandWindow::resolve_textbox_geometry`].
pub(super) struct LastPlacement {
    info: cordial_linker_sys::game_activity::RawTextBoxInfo,
    at: std::time::Instant,
    /// The canvas size this rectangle was accepted under, so a later ask that
    /// answers with the exact same numbers under a *different* canvas size can
    /// be told apart from a genuinely unmoved box -- see
    /// [`WaylandWindow::resolve_textbox_geometry`]'s stale-repeat check.
    canvas: (i32, i32),
}

/// One focus generation's worth of polling state for
/// [`WaylandWindow::polled_textbox_info`].
pub(super) struct PolledTextBoxInfo {
    /// Which focused box this is about. A new generation resets everything;
    /// handles are reused, generations are not.
    generation: u32,
    /// `textbox_property_generation()` as of the last ask. A change here
    /// means `onLuaTextBoxPropertyChangedCallback` fired since — the box
    /// restyled or resized without losing focus, so `generation` alone would
    /// not catch it — and is treated the same as a new box for the purpose
    /// of skipping the rate limit below, without touching `generation`
    /// itself, which is `android::input`'s signal to reseed the edit buffer.
    property_generation: u32,
    /// When the engine was last asked, so the rate limit has something to
    /// measure against.
    asked: std::time::Instant,
    /// The last answer good enough to place an editor from, if there has been
    /// one. `None` while the engine is still saying null or still mid-layout.
    usable: Option<cordial_linker_sys::game_activity::RawTextBoxInfo>,
    /// A nonzero rectangle seen on the most recent ask, not yet committed to
    /// `usable` because it has not been confirmed by a second, matching ask.
    ///
    /// Exists because of the search modal's own opening animation, measured
    /// 2026-09-24: focusing it drives `property_generation` forward on every
    /// resized frame, which bypasses `POLL_INTERVAL` below by that field's own
    /// design, so this function is asked dozens of times a second while the
    /// modal grows and every ask returns a slightly different rectangle
    /// (`x=427 w=455` down through many intermediate steps to the settled
    /// `x=332 w=592`, over roughly 700ms in that measurement). Committing
    /// each one to `usable` immediately paints the editor at every
    /// intermediate frame of the animation, narrower and offset from where
    /// the box actually ends up -- which is what a first click's editor
    /// "sitting above the box" turned out to be, not a stale cache or the
    /// wrong source. Requiring the same rectangle twice in a row before
    /// committing it waits out the animation instead of drawing every frame
    /// of it; `resolve_textbox_geometry`'s carry-over keeps the previous
    /// box's placement on screen for that whole window, which is already this
    /// file's "hold still rather than jump" behaviour for a zero spec, simply
    /// extended to a nonzero one that has not settled yet.
    pending: Option<cordial_linker_sys::game_activity::RawTextBoxInfo>,
}

impl WaylandWindow {
    pub(super) fn update_text_overlay(
        &self,
        generation: u32,
        revision: u64,
        text: &str,
        caret: i32,
        info: cordial_linker_sys::game_activity::RawTextBoxInfo,
        placed: Placed,
    ) {
        let mut cache = self.text_overlay_cache.lock().unwrap_or_else(|e| e.into_inner());
        let unchanged = cache.as_ref().is_some_and(|(g, r, old, old_caret, old_info)| {
            *g == generation && *r == revision && old == text && *old_caret == caret && *old_info == info
        });
        if unchanged {
            return;
        }
        *cache = Some((generation, revision, text.to_owned(), caret, info));
        drop(cache);
        // The editor is a GTK widget and so logical; what the devcontrol reports
        // is engine pixels, the units its clicks and screenshots are in.
        *LAST_EDITOR_RECT.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((info.x, info.y, info.width, info.height, placed.token()));
        let scale = self.scale();
        // **Which font this box is in, if the engine named one.**
        //
        // A synthesised spec is skipped rather than read: `fallback_textbox_info`
        // leaves every int at zero, and zero is a value the shipped table has no
        // row for. Reading it would report "id 0 is unresolvable" about a
        // number the engine never said, which is a stub lying about where its
        // input came from.
        let face = match (placed, super::editor_font::font_id(&info)) {
            (Placed::Fallback, _) | (_, None) => None,
            (_, Some(id)) => match super::editor_font::face_for_id(id) {
                Some(face) => Some((id, face)),
                None => {
                    // An id the shipped table has no row for -- a marketplace
                    // font, or one this build renumbered. Named once and then
                    // drawn in the default, because the alternatives are worse
                    // in both directions: drawing nothing makes typing
                    // invisible, and drawing silently leaves a wrong font
                    // looking like a rendering bug with no number to report.
                    let fallback = super::editor_font::default_face();
                    super::editor_font::log_unresolved(id, fallback);
                    fallback.map(|face| (id, face))
                }
            },
        };

        if super::input::trace_text() {
            // Which of the three sources won, and the numbers it won with.
            // Placement is the question this whole path exists to answer, and
            // it was previously only answerable by photographing the window --
            // `showKeyboard`'s spec is in the log but is not what gets used
            // when the getter or the fallback supplies the geometry instead.
            //
            // **Every named slot, on the same line as the family resolved
            // from the font one.** The slots stopped being candidates on
            // 2026-09-04 -- see `RawTextBoxInfo` -- but the line keeps all of
            // them together rather than shrinking to the two that are read,
            // because that is what made the naming possible: with the whole
            // spec and the outcome side by side, whichever int moved *and*
            // changed the family is the field. Split across two lines or two
            // sources it would need correlating by hand, which is how the last
            // five candidates survived a capture each.
            //
            // `multiline` earns its place here for a different reason: nothing
            // downstream lays a box out differently for it yet, so this line is
            // the only way to find out whether a box that reports it is also a
            // box that looks wrong.
            let (slot, id, family, ratio) = match (super::editor_font::font_slot(), face.as_ref()) {
                (Some(slot), Some((id, face))) => {
                    (slot.to_string(), id.to_string(), face.family.clone(), face.from_rbx_font_ratio)
                }
                (Some(slot), None) => (slot.to_string(), "n/a".to_owned(), "(process default)".to_owned(), 1.0),
                (None, _) => ("off".to_owned(), "n/a".to_owned(), "(process default)".to_owned(), 1.0),
            };
            tracing::trace!(target: "input::text",
                "text editor placed from {} x={} y={} w={} h={} \
                 xAlign={} yAlign={} multiline={} textInputType={} returnKeyType={} \
                 textWrapped={} fontSlot={slot} fontId={id} family={family:?} \
                 fontSize={} fromRbxFontRatio={ratio} drawnFontSize={}",
                placed.source(),
                info.x, info.y, info.width, info.height,
                info.x_alignment, info.y_alignment, info.multiline,
                info.text_input_type, info.return_key_type, info.text_wrapped,
                info.font_size, info.font_size * ratio,
            );
        }

        // **The size is corrected here, once, rather than left for
        // `host_window.rs` to guess at.** The engine's `fontSize` is
        // denominated in whichever font *it* would have drawn the box in, and
        // `fromRbxFontRatio` is that font's own manifest row saying how its
        // metrics relate to Android's -- so the correction belongs beside the
        // font lookup that resolved a face at all, not beside the Pango
        // attribute that only knows a number arrived. Left at 1.0 when no
        // per-box face was resolved, which is every id this build has no row
        // for and the synthesised fallback bar -- multiplying by an unknown
        // ratio would be a second guess, not a correction.
        let font_size = match face.as_ref() {
            Some((_, f)) => info.font_size * f.from_rbx_font_ratio,
            None => info.font_size,
        } / scale;

        self.host.0.set_text_overlay(Some(cordial_window::host_window::TextOverlay {
            text,
            caret_chars: caret,
            x: info.x / scale,
            y: info.y / scale,
            width: info.width / scale,
            height: info.height / scale,
            font_size,
            text_color: info.text_color as u32,
            font_family: face.as_ref().map(|(_, f)| f.family.as_str()),
            font_weight: face.as_ref().map_or(400, |(_, f)| f.weight),
            font_italic: face.as_ref().is_some_and(|(_, f)| f.italic),
            // Slot 10 is `textInputType`, named on 2026-09-04; the three
            // values are the ones observed on boxes that masked their text.
            // Roblox's own enum, not Android's `InputType` -- see the field.
            password: matches!(info.text_input_type, 5 | 9 | 10),
            // Picks the widget -- see `TextOverlay::multiline`.
            multiline: info.multiline != 0,
            text_wrapped: info.text_wrapped != 0,
            // Only the placed bar draws its own chrome. An editor held at the
            // previous box's place is still sitting on a real field and must
            // not suddenly grow a background.
            fallback: placed == Placed::Fallback,
            // Passed straight through rather than mapped to a GTK type here:
            // `host_window.rs` is where every other Android-to-Pango
            // conversion in this spec already lives (`pango_weight`, the CSS
            // colour string), and `gtk_xalign`/`vertical_placement` follow the
            // same pattern. See `RawTextBoxInfo::x_alignment` for why these
            // two ints are confirmed and not a guess.
            x_alignment: info.x_alignment,
            y_alignment: info.y_alignment,
        }));
        self.text_overlay_visible.store(true, Ordering::SeqCst);
        self.reconcile_stacking();
    }

    /// Where to draw the editor when the engine never told us where the box is.
    ///
    /// A bar across the lower third of the canvas, which is where an on-screen
    /// keyboard's own text would sit on the device this engine was built for.
    /// Deliberately not the exact box: we do not know where that is, and
    /// pretending to would put a correctly-styled editor in the wrong place,
    /// which reads as a rendering bug. A bar that is obviously a bar reads as
    /// what it is.
    fn fallback_textbox_info(&self) -> cordial_linker_sys::game_activity::RawTextBoxInfo {
        let (w, h) = match self.host.0.content_rect() {
            Some((_, _, w, h)) => (w as f32, h as f32),
            // No allocation yet is not a reason to draw nothing either; a
            // plausible default is still legible and still beats invisible.
            None => (1280.0, 720.0),
        };
        // `content_rect` is logical; the engine's own rectangles are canvas
        // pixels by the time they get here (`textbox_in_px`).
        let scale = self.scale();
        let (w, h) = (w * scale, h * scale);
        let width = (w * 0.6).max(240.0 * scale);
        let height = 44.0 * scale;
        cordial_linker_sys::game_activity::RawTextBoxInfo {
            x: (w - width) / 2.0,
            y: (h * 0.72).min(h - height - 8.0).max(0.0),
            width,
            height,
            font_size: 18.0 * scale,
            // White, which is legible against the engine's own dark chrome and
            // against most places a text box appears. The real spec carries the
            // box's colour and is preferred whenever it exists.
            text_color: 0x00FF_FFFFu32 as i32,
            // Explicit, not left to `Default::default()`'s zero. A synthesised
            // box has no real `yAlignment` to report, and `0` is `Top` --
            // `vertical_placement`'s Top branch would shrink this pill to one
            // line's height and anchor it at the top rather than centring it,
            // which is a regression in the one placement this project has
            // actually verified (`tools/text-input-e2e.py`, 2026-08-25).
            // `x_alignment`'s default of `0` (Left) needs no such override:
            // that already matches what this bar drew before alignment was
            // read at all.
            y_alignment: 1,
            ..Default::default()
        }
    }

    /// Ask `nativeGetTextBoxInfo` where the focused box is, at most ten times a
    /// second, and remember the last answer worth using.
    ///
    /// Only called when the spec `showKeyboard` volunteered is unusable, so on
    /// the common path this costs nothing at all.
    ///
    /// **Ten a second, and the number is a compromise between two measured
    /// things.** `sync_text_overlay` runs off `looper::pump`, which comes round
    /// roughly twenty times a second when idle, and a JNI call that constructs a Java
    /// object on every tick is a cost on the one thread this project defends.
    /// Against that, the search modal's geometry went from unusable to correct
    /// somewhere between 0 and 1 second after focus, so a poll interval near a
    /// second would be a visible lag before the editor jumped onto the field.
    /// 100 ms is half the pump rate -- at most every other tick -- and latches
    /// on within a tenth of a second of the engine having an answer.
    ///
    /// Polling continues after a usable answer arrives, because the answer
    /// moves: the modal's field measured `w=592` and then `w=564` once there
    /// was text in it. Following that costs one overlay rebuild, not one per
    /// tick, because `sync_text_overlay`'s cache compares the geometry it drew
    /// with the geometry it is about to draw and returns early when they match.
    fn polled_textbox_info(&self, generation: u32) -> Option<cordial_linker_sys::game_activity::RawTextBoxInfo> {
        /// Half the pump rate. See the doc comment.
        const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

        let native = super::input::textbox_info_native();
        if native.is_null() {
            return None;
        }
        let mut state = self.polled_textbox_info.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        let property_generation = cordial_linker_sys::game_activity::textbox_property_generation();
        match state.as_ref() {
            // Same box, no property change since, asked recently enough:
            // reuse whatever the last poll established rather than asking
            // again.
            Some(p) if p.generation == generation && p.property_generation == property_generation => {
                if now.duration_since(p.asked) < POLL_INTERVAL {
                    return p.usable;
                }
            }
            // A different box, the first one, or the same box with a property
            // change pending. Nothing carries over in the first two cases --
            // reusing another box's numbers is the thing `android_classes.cpp`
            // refuses by design -- and the third deliberately forces the ask
            // below rather than waiting out the rest of the interval, which
            // is the whole reason `property_generation` is tracked at all.
            _ => {
                *state = Some(PolledTextBoxInfo {
                    generation,
                    property_generation,
                    asked: now,
                    usable: None,
                    pending: None,
                });
            }
        }
        let carried = state.as_ref().and_then(|p| p.usable);
        let pending = state.as_ref().and_then(|p| p.pending);
        let canvas = super::canvas_size();
        // SAFETY: `native` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        let fresh = match unsafe { cordial_linker_sys::game_activity::textbox_info_now(native) }
            .map(|i| i.map(crate::android::textbox_in_px))
        {
            // **A zero height is the trap this call brings with it.** Asked on
            // the same pump tick as `showKeyboard`, the search modal answered
            // `x=596 y=10 w=42 h=0` -- caught mid-animation, expanding out of
            // the header search bar it replaces. Non-zero x, y and width make
            // it look like an answer; the zero height makes it invisible. Same
            // test as the remembered spec gets, for the same reason. A rectangle
            // that does not fit the current canvas at all gets the same
            // treatment, for the reason `info_fits_canvas` documents: this same
            // native answered a since-resized window's old geometry, unchanged,
            // on the real GNOME session.
            Ok(Some(i)) if i.width > 0.0 && i.height > 0.0 && Self::info_fits_canvas(&i, canvas) => Some(i),
            Ok(_) => None,
            Err(e) => {
                if super::input::trace_text() {
                    tracing::trace!(target: "input::text", "nativeGetTextBoxInfo failed: {e}");
                }
                None
            }
        };
        // **Confirm before committing.** `fresh` may be one frame of the
        // modal's own opening animation rather than its resting place -- see
        // `PolledTextBoxInfo::pending`'s doc comment. Only a rectangle that
        // repeats on two consecutive asks is trusted enough to place an
        // editor from; a still-moving one is held as `pending` and the
        // previous commit (or the carry-over above it, if there has not been
        // one yet) keeps the editor on screen meanwhile, same as a genuinely
        // unusable spec always has.
        let (answer, new_pending) = match fresh {
            Some(i) if pending == Some(i) => (Some(i), Some(i)),
            Some(i) => (carried, Some(i)),
            // A null answer is ordinary -- it is what the whole sign-in page
            // answers -- and unrelated to the animation this gate is for, so
            // it neither confirms nor restarts a pending rectangle; it only
            // keeps whatever was already committed rather than dropping an
            // editor that is currently placed correctly.
            None => (carried, pending),
        };
        *state = Some(PolledTextBoxInfo {
            generation,
            property_generation,
            asked: now,
            usable: answer,
            pending: new_pending,
        });
        answer
    }

    /// Whether a reported rectangle could plausibly belong to the window as it
    /// is *now*, rather than as it was the last time the engine answered.
    ///
    /// **Why this exists.** `nativeGetTextBoxInfo` answers from the engine's
    /// own idea of where the box is, and that idea does not update on a mere
    /// resize -- confirmed on the real GNOME session, 2026-09-28: focus a box
    /// fullscreen at 3440x1440 (placed at `x=1550`, dead centre of that
    /// width), leave fullscreen without losing focus, and the engine keeps
    /// answering `x=1550` in the new 1280-wide window -- 270px past the right
    /// edge. Cordial has no way to *tell* the engine a box lost focus (no
    /// native for it), so the only lever here is whether to *believe* the
    /// number, and a rectangle that does not fit inside the current canvas at
    /// all cannot be this window's honest answer.
    ///
    /// A generous margin rather than an exact bound: the sign this exists to
    /// catch is a rectangle that is grossly outside the canvas (planted from a
    /// since-resized window), not a few pixels of legitimate overhang from
    /// rounding. `(0, 0)` -- no canvas yet -- passes everything, the same
    /// "nothing to compare against, so do not guess" rule
    /// [`super::canvas_size`] documents for itself.
    fn info_fits_canvas(
        info: &cordial_linker_sys::game_activity::RawTextBoxInfo,
        (canvas_w, canvas_h): (i32, i32),
    ) -> bool {
        if canvas_w <= 0 || canvas_h <= 0 {
            return true;
        }
        const MARGIN: f32 = 8.0;
        info.x >= -MARGIN
            && info.y >= -MARGIN
            && info.x + info.width <= canvas_w as f32 + MARGIN
            && info.y + info.height <= canvas_h as f32 + MARGIN
    }

    /// Where the focused box is, from the best source that will answer.
    ///
    /// One function because there are two painters -- `sync_text_overlay` on
    /// the pump and `send_current_text` on every keystroke -- and they used to
    /// resolve this separately. When the `nativeGetTextBoxInfo` source was
    /// added only the first learned about it, so the editor sat correctly on
    /// the search modal until the user typed, at which point the other one
    /// re-placed it in the fallback bar from the same zeroed spec. Two callers
    /// deciding the same thing differently is the bug; one function is the fix.
    pub(super) fn resolve_textbox_geometry(
        &self,
        generation: u32,
    ) -> (cordial_linker_sys::game_activity::RawTextBoxInfo, Placed) {
        /// How long the editor may be held at the last box's place.
        ///
        /// Long enough to cover the search modal, which is the case this
        /// exists for: it focuses with a zeroed spec and `nativeGetTextBoxInfo`
        /// answers about a second later. Short enough that a box which will
        /// never report geometry still reaches the fallback bar promptly,
        /// rather than leaving the editor stranded on a field that is no longer
        /// on screen.
        const CARRY_OVER: std::time::Duration = std::time::Duration::from_millis(1_500);

        let canvas = super::canvas_size();
        // The engine's own answer to `nativeGetTextBoxInfo` wins over the spec
        // volunteered at focus time whenever it has one that repeated, because
        // the volunteered spec is a snapshot: a box whose ancestor moves, or
        // whose window is resized, keeps its old rectangle there and the editor
        // stays behind. mocktail polls for the same reason while a box has
        // focus. `polled_textbox_info` rate-limits itself, so this is one JNI
        // call per interval, not per pump.
        let volunteered = match cordial_linker_sys::game_activity::focused_textbox_info()
            .map(crate::android::textbox_in_px)
        {
            Some(info) if info.width > 0.0 && info.height > 0.0 && Self::info_fits_canvas(&info, canvas) => Some(info),
            _ => None,
        };
        let found = self.polled_textbox_info(generation).or(volunteered);
        let mut last = self.last_placement.lock().unwrap_or_else(|e| e.into_inner());
        // **A repeat under a different canvas is not confirmation, it is the
        // same staleness `info_fits_canvas` cannot see.** That check only
        // catches a rectangle that no longer fits *at all* -- the fullscreen
        // case, going back to a smaller window. Going the other way, a
        // windowed rectangle placed well inside a since-fullscreened canvas
        // still fits it easily, and passes, while being just as wrong: on the
        // real GNOME session, focusing at `x=470` in a 1280-wide window and
        // then entering fullscreen (3440 wide) kept answering `x=470`
        // indefinitely, and the editor sat near the top-left corner instead of
        // the re-laid-out field. The engine has no native to tell it a box
        // lost focus, so the only signal available here is exactly this: the
        // *identical* rectangle, bit for bit, surviving a canvas size it was
        // never placed under.
        let found = match (found, last.as_ref()) {
            (Some(info), Some(p)) if info == p.info && p.canvas != canvas => None,
            (found, _) => found,
        };
        if let Some(info) = found {
            *last = Some(LastPlacement { info, at: std::time::Instant::now(), canvas });
            return (info, Placed::Engine);
        }
        // **Hold still rather than jump.** Clicking the home search bar opens a
        // modal, and the engine focuses that modal before it has laid out: the
        // spec is `x=0 y=0 w=0 h=0` and the real numbers arrive about a second
        // afterwards. Falling straight through to the placed bar sent the
        // editor to the bottom of the window for that second and then back up
        // to a field ten pixels from where it started -- measured on
        // 2026-08-25, two fallback placements in one focus, both of them
        // visible. The modal replaces the search bar in the same place at the
        // same height, so staying put is very nearly right and is never as
        // wrong as the bottom of the screen.
        if let Some(p) = last.as_ref() {
            if p.at.elapsed() < CARRY_OVER {
                return (p.info, Placed::Carried);
            }
        }
        (self.fallback_textbox_info(), Placed::Fallback)
    }

    pub(super) fn sync_text_overlay(&self) {
        let Some(_which) = cordial_linker_sys::game_activity::focused_textbox() else {
            if self.text_overlay_visible.swap(false, Ordering::SeqCst) {
                *self.text_overlay_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
                *LAST_EDITOR_RECT.lock().unwrap_or_else(|e| e.into_inner()) = None;
                self.host.0.set_text_overlay(None);
                self.reconcile_stacking();
            }
            return;
        };
        // Before the revision is read, because applying the engine's text is
        // what moves it -- reading first would draw the old text for one more
        // tick, and an engine-side clear would show a tick late.
        super::input::apply_engine_text();
        let generation = cordial_linker_sys::game_activity::textbox_generation();
        let revision = super::input::text_buffer_revision();
        // **A missing spec is not a reason to draw nothing.**
        //
        // The engine does not paint a focused TextBox's own text -- established
        // in docs/analysis/log-text-entry.md §1 from the dex and confirmed by experiment -- so if
        // this returns early the characters are invisible while the box has
        // focus. Reported exactly that way: "characters are still invisible
        // till unfocus".
        //
        // **"and the engine finally draws them" is measured, and something has
        // since broken it.** Reported 2026-08-31: "when you have a text box,
        // you click off the text box, the text becomes invisible", on Intel
        // graphics under Mutter.
        //
        // That is a regression, not the engine's ordinary behaviour. §"Why the
        // text is invisible while you type" in docs/analysis/log-text-entry.md has the table, from
        // 2026-08-03: at t=44 the password field is clicked, the username box
        // blurs, and the window shows `abc`. Refocusing empties it again and
        // typing `d` gives `xyzd` on the next blur. The engine holds the text
        // the whole time and withholds only the drawing, and only while the
        // box has focus.
        //
        // **It is also not Sober's NVIDIA text-renderer bug**, which is what
        // this comment said for one commit. Sober #1845 and #1026 are real and
        // are a different fault: NVIDIA on Sway, DWL, Niri or Hyprland, fine on
        // KDE Plasma on the same system, answered by Sober's own maintainer
        // with an opt-in `SOBER_FORCE_NEW_TEXT_RENDERER`. Intel under Mutter is
        // on the working side of every one of those correlations, so citing
        // them here was an attribution to the first neighbouring bug that
        // looked similar. Left written down because it is the kind of wrong
        // answer that is easy to reach twice.
        //
        // What changed between the 2026-08-03 measurement and the report is
        // this overlay: back then nothing was drawn during editing and the
        // engine's blur-time rendering was the only rendering there was. The
        // suspicion is therefore that something on the blur path clears the
        // engine's copy -- `connect_editor_changed` guards against exactly that
        // by returning when no box has focus, so if it is that, the guard is
        // losing a race rather than missing.
        //
        // Unmeasured. `CORDIAL_LOG=input::text=trace` across focus, type, blur
        // settles it: an empty `syncTextbox` going out at blur means the text is being
        // cleared, and no such call means the engine has it and stopped
        // drawing it.
        //
        // The spec is the geometry Android would style a real EditText with, and
        // it arrives either as `showKeyboard`'s NativeTextBoxInfo or from a
        // remembered `<init>`.
        //
        // **This used to say "on the sign-in page neither fires", and that is
        // no longer true.** It was true when it was written, and it stopped
        // being true when the `<init>` hook was corrected to the dex's real
        // fifteen-argument signature: the spec was always being constructed,
        // Cordial was simply not capturing it, so `spec_known` was false and
        // the page looked as though it volunteered nothing. Measured on
        // 2026-08-25 on a fresh signed-out profile, the username field arrives
        // here as `x=470 y=264 w=340 h=22` and the password field as
        // `x=470 y=330 w=304 h=22`, both from `showKeyboard`, both correct on
        // a composited screenshot. The old sentence survived the fix that
        // falsified it, which is the ordinary way a comment starts lying.
        //
        // **Asking the engine directly helps on some pages and not others, and
        // this used to say only the half of that which was measured first.**
        // `nativeGetTextBoxInfo` returned null for the whole of the sign-in
        // page over three runs -- taken before that hook fix, and not re-run
        // since, because `showKeyboard` now answers first there and the getter
        // is never reached. Treat it as history rather than as a current
        // reading. For the search modal,
        // the box that arrives here with `w=0 h=0`, the same call returns real
        // geometry about a second later: `x=596 y=10 w=42 h=0` on the pump tick
        // after focus, then `x=332 y=10 w=592 h=36` at one second and for the
        // rest of the box's life, twice out of two runs on 2026-08-25 with
        // identical numbers. So the engine has the geometry; what it does not
        // have is the geometry at the moment it volunteers a spec.
        //
        // Hence the order below: `showKeyboard` first because it is exact and
        // free, the getter second and only when the first is unusable, the
        // fallback bar third and only when neither answered. See
        // [`Self::polled_textbox_info`] for the rate limit and why it is 10 Hz.
        //
        // **The fallback below is now a safety net nothing currently lands
        // in, and it stays.** Every box tried on 2026-08-25 -- the home search
        // bar, the search modal it opens, the sign-in username and password
        // fields -- is placed from real geometry by one of the two sources
        // above. No box is known that supplies neither. That is a reason to
        // keep the net rather than to remove it: it has been reached before,
        // the set of boxes here is not the set of boxes Roblox ships, and the
        // failure it catches is invisible typing, which is the bug this whole
        // path exists for. It is untested as of that date and should be
        // treated as such.
        //
        // So when there is no spec, place the editor ourselves rather than
        // abandoning it. It will not sit exactly over the box, and that is the
        // honest trade: a legible bar in a fixed place beats invisible typing,
        // and the alternative on offer -- reusing the previous box's numbers --
        // is the one `android_classes.cpp` already refuses, because an editor
        // styled from a stale spec looks like a layout bug rather than a missing
        // value.
        // **A zero-sized spec is not geometry, and it is worse than none.**
        //
        // Roblox hands out both. Clicking the home search bar gives
        // `x=516 y=10 w=358 h=36`, which is exactly where that bar is; the
        // search modal it opens then reports `x=0 y=0 w=0 h=0`. Taking the
        // second at face value places a 0x0 editor -- present, correct, and
        // invisible -- and, worse, it looks like a real spec so the fallback
        // never runs. Found by `tools/text-entry-check.sh` on its first pass,
        // which is the whole reason that script exists.
        let (info, placed) = self.resolve_textbox_geometry(generation);
        if self
            .text_overlay_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|(g, r, _, _, old_info)| *g == generation && *r == revision && *old_info == info)
        {
            return;
        }
        let (text, caret) = super::input::text_buffer_snapshot();
        self.update_text_overlay(generation, super::input::text_buffer_revision(), &text, caret, info, placed);
    }
}
