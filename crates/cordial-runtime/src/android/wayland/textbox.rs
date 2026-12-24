//! Where the focused TextBox is, and the GTK editor drawn over it.

use std::sync::atomic::Ordering;
use std::sync::Mutex;

use super::WaylandWindow;

/// The editor's rectangle and the name of the source that placed it.
pub(crate) type EditorRect = (f32, f32, f32, f32, &'static str);

/// Where the editor was last put, for the development control surface. Published
/// because it cannot be derived from outside: the engine's volunteered spec is
/// legitimately `0x0` for a second on the search modal.
pub(crate) static LAST_EDITOR_RECT: Mutex<Option<EditorRect>> = Mutex::new(None);

/// Which source put the editor where it is. See
/// [`WaylandWindow::resolve_textbox_geometry`].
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

/// The last placement the engine vouched for, to carry over while the next box's
/// geometry has not arrived.
pub(super) struct LastPlacement {
    info: cordial_linker_sys::game_activity::RawTextBoxInfo,
    at: std::time::Instant,
    /// The canvas it was accepted under, to spot a stale repeat
    /// ([`WaylandWindow::resolve_textbox_geometry`]).
    canvas: (i32, i32),
}

/// One focus generation's worth of polling state for
/// [`WaylandWindow::polled_textbox_info`].
pub(super) struct PolledTextBoxInfo {
    /// Which focused box this is about. A new generation resets everything;
    /// handles are reused, generations are not.
    generation: u32,
    /// `textbox_property_generation()` at the last ask. A change (restyled or
    /// resized while focused) skips the rate limit, without touching
    /// `generation`, which reseeds the edit buffer.
    property_generation: u32,
    /// When the engine was last asked, so the rate limit has something to
    /// measure against.
    asked: std::time::Instant,
    /// The last answer good enough to place an editor from, if there has been
    /// one. `None` while the engine is still saying null or still mid-layout.
    usable: Option<cordial_linker_sys::game_activity::RawTextBoxInfo>,
    /// A rectangle seen once and not yet committed. The search modal's opening
    /// animation forces an ask on every frame, and committing each one drew the
    /// editor short of and above the box, so a rectangle must repeat.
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
        // A synthesised spec is skipped: its zero ids were never said by the
        // engine.
        let face = match (placed, super::editor_font::font_id(&info)) {
            (Placed::Fallback, _) | (_, None) => None,
            (_, Some(id)) => match super::editor_font::face_for_id(id) {
                Some(face) => Some((id, face)),
                None => {
                    // Unknown id (marketplace font or renumbering): logged once
                    // and drawn in the default.
                    let fallback = super::editor_font::default_face();
                    super::editor_font::log_unresolved(id, fallback);
                    fallback.map(|face| (id, face))
                }
            },
        };

        if super::input::trace_text() {
            // The winning source and its numbers, with every named slot and the
            // resolved family on one line, so the field that changes the family
            // can be read off. `multiline` is logged because nothing lays a box
            // out differently for it yet.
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

        // The engine's `fontSize` is in its own font's metrics;
        // `fromRbxFontRatio` converts. 1.0 with no resolved face.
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
            // Passed through; `host_window.rs` does the Android-to-Pango
            // conversions. See `RawTextBoxInfo::x_alignment`.
            x_alignment: info.x_alignment,
            y_alignment: info.y_alignment,
        }));
        self.text_overlay_visible.store(true, Ordering::SeqCst);
        self.reconcile_stacking();
    }

    /// Where to draw the editor when the engine never said where the box is: a
    /// bar across the lower third. Obviously a bar on purpose, since a styled
    /// editor in the wrong place would read as a rendering bug.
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
            // 1, not the default 0 (`Top`), which would shrink the bar to one
            // line at the top. `x_alignment`'s 0 (Left) is fine.
            y_alignment: 1,
            ..Default::default()
        }
    }

    /// Ask `nativeGetTextBoxInfo` where the focused box is, at most ten times a
    /// second, keeping the last usable answer. Only called when `showKeyboard`'s
    /// spec is unusable.
    ///
    /// 10 Hz is half the pump rate: a JNI call building a Java object costs that
    /// thread, and the search modal's answer arrives within a second of focus.
    /// Polling goes on after a usable answer because the rectangle moves (the
    /// field narrows once it has text).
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
            // A new box carries nothing over; a property change forces the ask
            // below without waiting out the interval.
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
            // A zero height (the modal mid-animation: `w=42 h=0`) looks like an
            // answer and draws nothing. A rectangle outside the canvas is stale
            // too (`info_fits_canvas`).
            Ok(Some(i)) if i.width > 0.0 && i.height > 0.0 && Self::info_fits_canvas(&i, canvas) => Some(i),
            Ok(_) => None,
            Err(e) => {
                if super::input::trace_text() {
                    tracing::trace!(target: "input::text", "nativeGetTextBoxInfo failed: {e}");
                }
                None
            }
        };
        // Commit only a rectangle that repeats; a moving one stays `pending` and
        // the previous placement holds (see `PolledTextBoxInfo::pending`).
        let (answer, new_pending) = match fresh {
            Some(i) if pending == Some(i) => (Some(i), Some(i)),
            Some(i) => (carried, Some(i)),
            // A null answer (ordinary on the sign-in page) neither confirms nor
            // restarts a pending rectangle.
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

    /// Whether a reported rectangle could belong to the window as it is *now*.
    ///
    /// The engine's answer does not update on a mere resize (leaving fullscreen
    /// kept a box 270 px past the right edge, seen on GNOME), and no native says
    /// a box lost focus. A generous margin, to catch only grossly outside.
    /// `(0, 0)`, no canvas yet, passes everything.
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

    /// Where the focused box is, from the best source that will answer. One
    /// function for both painters (`sync_text_overlay` and
    /// `send_current_text`), which must not decide differently.
    pub(super) fn resolve_textbox_geometry(
        &self,
        generation: u32,
    ) -> (cordial_linker_sys::game_activity::RawTextBoxInfo, Placed) {
        /// How long the editor is held at the last box's place: long enough for
        /// the search modal, which answers about a second after focus, short
        /// enough that a box with no geometry still reaches the fallback bar.
        const CARRY_OVER: std::time::Duration = std::time::Duration::from_millis(1_500);

        let canvas = super::canvas_size();
        // A repeated `nativeGetTextBoxInfo` answer beats the volunteered spec,
        // which is a snapshot and does not follow a moved ancestor or a resize.
        let volunteered = match cordial_linker_sys::game_activity::focused_textbox_info()
            .map(crate::android::textbox_in_px)
        {
            Some(info) if info.width > 0.0 && info.height > 0.0 && Self::info_fits_canvas(&info, canvas) => Some(info),
            _ => None,
        };
        let found = self.polled_textbox_info(generation).or(volunteered);
        let mut last = self.last_placement.lock().unwrap_or_else(|e| e.into_inner());
        // The identical rectangle under a different canvas is stale, not
        // confirmation: a windowed one still "fits" after going fullscreen and
        // the editor sat near the top-left (GNOME).
        let found = match (found, last.as_ref()) {
            (Some(info), Some(p)) if info == p.info && p.canvas != canvas => None,
            (found, _) => found,
        };
        if let Some(info) = found {
            *last = Some(LastPlacement { info, at: std::time::Instant::now(), canvas });
            return (info, Placed::Engine);
        }
        // **Hold still rather than jump.** The search modal focuses with a zero
        // spec and replaces the search bar in the same place, so staying put
        // beats a second at the bottom of the window.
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
        // **A missing spec is not a reason to draw nothing.** The engine does not
        // paint a focused TextBox's own text
        // (`docs/analysis/log-text-entry.md` §1), so returning early makes typing
        // invisible. Geometry comes from `showKeyboard`, then the getter (the
        // search modal's arrives about a second late), then the fallback bar;
        // see [`Self::resolve_textbox_geometry`]. No known box reaches the bar
        // now, so it is untested. Never reuse the previous box's numbers beyond
        // the carry-over.
        //
        // Open: text can stay invisible after blur, see the same file.
        //
        // **A zero-sized spec is not geometry**: it would place an invisible 0x0
        // editor and stop the fallback running (`tools/text-entry-check.sh`).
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
