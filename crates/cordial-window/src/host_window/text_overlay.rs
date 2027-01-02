//! The GTK text editors drawn over a focused Roblox text box.

use super::{ActivatedSink, ChangedSink, HostWindow, Rect};
use crate::editor::{
    cursor, editor_colour_sheet, gtk_justification, gtk_xalign, multiline_placement, note_replaced, pango_weight,
    vertical_placement,
};
use libadwaita::gtk;
use libadwaita::prelude::*;

/// The bare `gtk::Text` for a one-line box, hidden until a box takes focus.
pub(super) fn single_line_editor(
    seeding: &std::rc::Rc<std::cell::Cell<bool>>,
    changed: &ChangedSink,
    activated: &ActivatedSink,
) -> gtk::Text {
    let editor = gtk::Text::new();
    editor.set_visible(false);
    editor.add_css_class("cordial-editor");
    // The engine has already drawn the box; the editor supplies only the text
    // and the caret. `gtk::Text` draws no frame (there is deliberately no
    // `set_has_frame`), and CSS turns off the background and padding.
    editor.set_overflow(gtk::Overflow::Hidden);
    // **No pointer over a focused box.** Roblox draws its own cursor into the
    // frame, and the editor's rectangle is unioned into the parent's input region,
    // so GDK owns the pointer there and would otherwise show a system cursor.
    // `cursor` is `none`.
    editor.set_cursor_from_name(cursor());

    {
        let sink = activated.clone();
        editor.connect_activate(move |_| {
            if let Some(cb) = sink.borrow().as_ref() {
                cb();
            }
        });
    }
    {
        // One closure for both signals: `syncTextboxTextAndCursorPosition2`
        // takes text and caret together, and two handlers would send the engine
        // a caret for text it had not been told about.
        let seeding = seeding.clone();
        let sink = changed.clone();
        let widget = editor.clone();
        let notify: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(move || {
            if seeding.get() {
                return;
            }
            if let Some(cb) = sink.borrow().as_ref() {
                cb(widget.text().as_str(), widget.position());
            }
        });
        let on_text = notify.clone();
        editor.connect_changed(move |_| on_text());
        editor.connect_notify_local(Some("cursor-position"), move |_, _| notify());
    }
    editor
}

/// The `gtk::TextView` for a box with `MultiLine`, the scroller it sits in and
/// the tag that carries its font.
pub(super) fn multiline_editor(
    seeding: &std::rc::Rc<std::cell::Cell<bool>>,
    changed: &ChangedSink,
) -> (gtk::TextView, gtk::ScrolledWindow, gtk::TextTag) {
    // The multi-line editor: a `gtk::TextView` in a `gtk::ScrolledWindow`,
    // with the same cursor and CSS reasoning as `editor` above.
    let editor_multiline = gtk::TextView::new();
    editor_multiline.add_css_class("cordial-editor-multiline");
    editor_multiline.set_overflow(gtk::Overflow::Hidden);
    editor_multiline.set_cursor_from_name(cursor());
    let editor_multiline_scroll = gtk::ScrolledWindow::new();
    editor_multiline_scroll.set_child(Some(&editor_multiline));
    editor_multiline_scroll.set_has_frame(false);
    editor_multiline_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    editor_multiline_scroll.add_css_class("cordial-editor-multiline-scroll");
    editor_multiline_scroll.set_visible(false);

    // One tag, restyled in place, carries the font: see
    // [`HostWindow::editor_multiline_tag`].
    let editor_multiline_tag = gtk::TextTag::new(Some("cordial-editor-style"));
    let multiline_buffer = editor_multiline.buffer();
    multiline_buffer.tag_table().add(&editor_multiline_tag);

    {
        // Same shape as `editor`'s notify closure above: text and caret
        // are one fact to the engine, so both signals feed one sink.
        let seeding = seeding.clone();
        let sink = changed.clone();
        let buf = multiline_buffer.clone();
        let notify: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(move || {
            if seeding.get() {
                return;
            }
            if let Some(cb) = sink.borrow().as_ref() {
                let (start, end) = buf.bounds();
                let caret = buf.iter_at_mark(&buf.get_insert()).offset();
                cb(buf.text(&start, &end, true).as_str(), caret);
            }
        });
        let on_text = notify.clone();
        multiline_buffer.connect_changed(move |_| on_text());
        multiline_buffer.connect_notify_local(Some("cursor-position"), move |_, _| notify());
    }
    {
        // Retag the whole buffer on every change, because a tag does not
        // extend to text typed at its edges. On `changed`: `insert-text`
        // runs before the edit and would miss the new text.
        let tag = editor_multiline_tag.clone();
        multiline_buffer.connect_changed(move |buf| {
            let (start, end) = buf.bounds();
            buf.apply_tag(&tag, &start, &end);
        });
    }
    (editor_multiline, editor_multiline_scroll, editor_multiline_tag)
}

/// The Android editor rectangle Roblox asks the platform to paint over its
/// surface while a TextBox has focus.
pub struct TextOverlay<'a> {
    pub text: &'a str,
    pub caret_chars: i32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Device pixels like `x`/`y`, except that the runtime may already have multiplied
    /// the engine's number by the font's `fromRbxFontRatio` (see
    /// `android::editor_font`).
    pub font_size: f32,
    pub text_color: u32,
    pub password: bool,
    /// The family this box is drawn in, resolved from the APK's font table. Per box
    /// because a game restyles individual TextBoxes. `None` falls back to the family
    /// [`HostWindow::set_editor_font_family`] installed.
    pub font_family: Option<&'a str>,
    /// OpenType weight (400 regular, 700 bold), meaningful only with `font_family`.
    /// Without it Medium, Bold and ExtraBold collapse into Regular.
    pub font_weight: i32,
    pub font_italic: bool,
    /// True when the engine gave no geometry and Cordial placed the editor
    /// itself. Such an editor is not sitting on the box, so it has to carry its
    /// own chrome to be legible -- see the CSS class below.
    pub fallback: bool,
    /// Roblox's `Enum.TextXAlignment`: `Left` = 0, `Right` = 1, `Center` = 2, as
    /// `CordialTextBoxInfo::x_alignment` carries it. See [`gtk_xalign`].
    pub x_alignment: i32,
    /// Roblox's `Enum.TextYAlignment`: `Top` = 0, `Center` = 1, `Bottom` = 2.
    /// `gtk::Text` has no such property, so [`vertical_placement`] resizes it.
    pub y_alignment: i32,
    /// Roblox's `TextBox.MultiLine`. `true` uses [`HostWindow::editor_multiline`]
    /// instead of [`HostWindow::editor`].
    pub multiline: bool,
    /// Roblox's `TextBox.TextWrapped`. Only the multi-line editor consults it.
    pub text_wrapped: bool,
}

impl HostWindow {
    /// devctl's `paste`: insert at the caret, replacing a selection as Ctrl+V does.
    /// The signals are synchronous, so the changed callback has run on return. There
    /// is no `editor_seeding` guard because this is input. Newlines become spaces,
    /// this being the single-line widget. The caller has checked a box has focus.
    pub fn editor_paste_at_caret(&self, text: &str) -> usize {
        let text = text.replace('\n', " ");
        self.editor.delete_selection();
        let mut pos = self.editor.position();
        self.editor.insert_text(&text, &mut pos);
        self.editor.set_position(pos);
        self.editor.text().chars().count()
    }

    /// devctl's `settext`: replace the whole contents and put the caret at the end.
    /// Not select-all and paste; see `clipboard::set_text`. Newlines become spaces.
    pub fn editor_set_text(&self, text: &str) -> usize {
        let text = text.replace('\n', " ");
        self.editor.set_text(&text);
        self.editor.set_position(text.chars().count() as i32);
        self.editor.text().chars().count()
    }

    /// The multi-line counterpart of [`Self::editor_paste_at_caret`]. Newlines are
    /// kept.
    ///
    /// Caller has checked a box has focus and that it is multi-line.
    pub fn editor_multiline_paste_at_caret(&self, text: &str) -> usize {
        let buffer = self.editor_multiline.buffer();
        buffer.delete_selection(false, true);
        buffer.insert_at_cursor(text);
        buffer.char_count() as usize
    }

    /// [`Self::editor_set_text`]'s multi-line counterpart: replace the whole
    /// buffer and place the caret at the end.
    pub fn editor_multiline_set_text(&self, text: &str) -> usize {
        let buffer = self.editor_multiline.buffer();
        buffer.set_text(text);
        let end = buffer.end_iter();
        buffer.place_cursor(&end);
        buffer.char_count() as usize
    }

    /// Which editor [`Self::set_text_overlay`] last showed -- `true` for
    /// [`Self::editor_multiline`], `false` for [`Self::editor`] or for no box
    /// focused at all. What the runtime's devctl `paste`/`settext` reads to
    /// decide which of the two pairs of methods above to call.
    pub fn editor_multiline_active(&self) -> bool {
        self.editor_active_multiline.get()
    }

    /// Place or hide the editor over the canvas, the desktop's counterpart of
    /// Android's transparent `EditText`. Subsurface stacking is the caller's job.
    ///
    /// **The widget owns the text; this only seeds it**, writing when it differs: a
    /// blind `set_text` each tick resets the selection and comes back through
    /// [`Self::connect_editor_changed`] as typing.
    pub fn set_text_overlay(&self, overlay: Option<TextOverlay<'_>>) {
        let Some(overlay) = overlay else {
            self.editor.set_visible(false);
            self.editor_multiline_scroll.set_visible(false);
            self.text_layer.set_can_target(false);
            self.editor_rect.set(None);
            self.editor_active_multiline.set(false);
            // Seeded, not typed: clearing on blur must not reach the engine as
            // an edit that empties the box the user just finished filling in.
            self.editor_seeding.set(true);
            self.editor.set_text("");
            self.editor_seeding.set(false);
            self.editor_multiline_seeding.set(true);
            self.editor_multiline.buffer().set_text("");
            self.editor_multiline_seeding.set(false);
            self.refresh_input_region();
            self.window.queue_draw();
            return;
        };

        let (x, y) = (overlay.x.round() as i32, overlay.y.round() as i32);
        let (w, h) = (overlay.width.max(1.0).round() as i32, overlay.height.max(1.0).round() as i32);

        // CSS, not Pango attributes, because GTK paints the caret from
        // `caret-color` and ignores a foreground attribute, giving a white caret
        // on Roblox's light search field. Both editors share one sheet since only
        // one is visible.
        let rgb = format!(
            "#{:02x}{:02x}{:02x}",
            (overlay.text_color >> 16) & 0xff,
            (overlay.text_color >> 8) & 0xff,
            overlay.text_color & 0xff
        );
        self.editor_css.load_from_string(&editor_colour_sheet(&rgb));

        self.editor_active_multiline.set(overlay.multiline);
        // Each branch returns the rectangle it drew at, which the input-region
        // punch must match: a `Top` or `Bottom` editor is shorter than the box
        // (`the_editor_is_clickable_where_it_is_drawn`).
        let placed = if overlay.multiline {
            self.editor.set_visible(false);
            self.set_multiline_overlay(&overlay, x, y, w, h)
        } else {
            self.editor_multiline_scroll.set_visible(false);
            self.set_singleline_overlay(&overlay, x, y, w, h)
        };

        self.text_layer.set_can_target(true);
        self.editor_rect.set(Some(placed));
        self.refresh_input_region();
        self.window.queue_draw();
    }

    /// The single-line branch of [`Self::set_text_overlay`].
    fn set_singleline_overlay(&self, overlay: &TextOverlay<'_>, x: i32, y: i32, w: i32, h: i32) -> Rect {
        // Absolute size: the engine's `fontSize` is in the same units as the
        // rectangle, so no DPI conversion. **Not a CSS `font-size`**, which the
        // desktop's text scaling multiplies.
        let attrs = gtk::pango::AttrList::new();
        attrs.insert(gtk::pango::AttrSize::new_size_absolute(
            (overlay.font_size.max(1.0) * gtk::pango::SCALE as f32).round() as i32,
        ));
        // The family matters as much as the size, or focusing redraws the string
        // in the desktop font. Weight and style apply only with a family, or they
        // would restyle that font.
        let per_box = overlay.font_family;
        let process_wide = self.editor_font_family.borrow();
        if let Some(family) = per_box.or(process_wide.as_deref()) {
            attrs.insert(gtk::pango::AttrString::new_family(family));
        }
        if per_box.is_some() {
            attrs.insert(gtk::pango::AttrInt::new_weight(pango_weight(overlay.font_weight)));
            attrs.insert(gtk::pango::AttrInt::new_style(if overlay.font_italic {
                gtk::pango::Style::Italic
            } else {
                gtk::pango::Style::Normal
            }));
        }
        drop(process_wide);
        self.editor.set_attributes(Some(&attrs));

        // Set on every call: one widget serves every box, so a `Right` box must
        // not leak into the next.
        self.editor.set_alignment(gtk_xalign(overlay.x_alignment));

        // GTK's own masking, not bullets, so the widget holds the real text and
        // caret, paste and selection mean what they say.
        self.editor.set_visibility(!overlay.password);

        // **Masking does not imply the purpose**: without it an IME may offer
        // candidates for, and learn, a password. Set both ways, since one widget
        // serves every box.
        self.editor.set_input_purpose(if overlay.password {
            gtk::InputPurpose::Password
        } else {
            gtk::InputPurpose::FreeForm
        });

        // No clipboard guard on purpose: GTK copies the invisible char, not the
        // password, so disabling `clipboard.copy` would protect nothing.

        let shown = self.editor.text();
        if shown != overlay.text {
            note_replaced(&shown, overlay.text);
            self.editor_seeding.set(true);
            self.editor.set_text(overlay.text);
            self.editor.set_position(overlay.caret_chars);
            self.editor_seeding.set(false);
        }

        // Measured after the attributes are set, since the natural height is the
        // drawn font's line height. `Center` leaves `y`/`h` unchanged.
        let (_, natural_h, _, _) = self.editor.measure(gtk::Orientation::Vertical, -1);
        let (y, h) = vertical_placement(overlay.y_alignment, y, h, natural_h);

        self.editor.set_size_request(w, h);
        self.text_layer.move_(&self.editor, x as f64, y as f64);

        // A synthesised placement floats over whatever is there, such as Roblox's
        // white search dropdown, where white text is invisible without a backing.
        if overlay.fallback {
            self.editor.add_css_class("cordial-text-fallback");
        } else {
            self.editor.remove_css_class("cordial-text-fallback");
        }

        self.editor.set_visible(true);
        if !self.editor.has_focus() {
            // **`grab_focus_without_selecting`**: a plain `grab_focus` selects
            // everything (`gtk-entry-select-on-focus`), and the next keystroke
            // replaces the box's contents.
            self.editor.grab_focus_without_selecting();
        }
        // **Do not touch the selection here.** This repaint follows every cursor
        // move, so collapsing it would destroy each selection the user makes.
        (x, y, w, h)
    }

    /// The multi-line branch of [`Self::set_text_overlay`]. Styled through
    /// [`Self::editor_multiline_tag`], never shrunk ([`multiline_placement`]), and not
    /// masked: no masked box has been seen with `multiline=1`, and drawing one
    /// unmasked beats drawing nothing.
    fn set_multiline_overlay(&self, overlay: &TextOverlay<'_>, x: i32, y: i32, w: i32, h: i32) -> Rect {
        let tag = &self.editor_multiline_tag;
        tag.set_size((overlay.font_size.max(1.0) * gtk::pango::SCALE as f32).round() as i32);
        let per_box = overlay.font_family;
        let process_wide = self.editor_font_family.borrow();
        tag.set_family(per_box.or(process_wide.as_deref()));
        drop(process_wide);
        if per_box.is_some() {
            tag.set_weight(overlay.font_weight);
            tag.set_style(if overlay.font_italic { gtk::pango::Style::Italic } else { gtk::pango::Style::Normal });
        } else {
            // Reset to the default, so one box's weight does not carry to the next.
            tag.set_weight(400);
            tag.set_style(gtk::pango::Style::Normal);
        }

        self.editor_multiline.set_justification(gtk_justification(overlay.x_alignment));
        self.editor_multiline.set_wrap_mode(if overlay.text_wrapped {
            gtk::WrapMode::WordChar
        } else {
            gtk::WrapMode::None
        });

        let buffer = self.editor_multiline.buffer();
        let (start, end) = buffer.bounds();
        let shown = buffer.text(&start, &end, true);
        if shown != overlay.text {
            note_replaced(&shown, overlay.text);
            self.editor_multiline_seeding.set(true);
            buffer.set_text(overlay.text);
            // Inside the guard: a cursor move after `set_text` fires the cursor
            // signal, which would send the engine's own text back to it.
            let at = buffer.iter_at_offset(overlay.caret_chars.max(0));
            buffer.place_cursor(&at);
            self.editor_multiline_seeding.set(false);
        }
        // The `changed` handler covers typing; this covers the seed above and a
        // change of style alone, which fires no `changed`.
        let (start, end) = buffer.bounds();
        buffer.apply_tag(tag, &start, &end);
        // Only when the runtime's caret differs from the widget's, so a tick does
        // not fight the user's cursor. Guarded like the seed: the runtime already
        // has this caret, and reporting it back reads as the player's own move.
        let target = buffer.iter_at_offset(overlay.caret_chars.max(0));
        if buffer.iter_at_mark(&buffer.get_insert()).offset() != target.offset() {
            self.editor_multiline_seeding.set(true);
            buffer.place_cursor(&target);
            self.editor_multiline_seeding.set(false);
        }

        let (y, h) = multiline_placement(y, h);
        self.editor_multiline_scroll.set_size_request(w, h);
        self.text_layer.move_(&self.editor_multiline_scroll, x as f64, y as f64);

        if overlay.fallback {
            self.editor_multiline_scroll.add_css_class("cordial-text-fallback");
        } else {
            self.editor_multiline_scroll.remove_css_class("cordial-text-fallback");
        }

        self.editor_multiline_scroll.set_visible(true);
        if !self.editor_multiline.has_focus() {
            // `TextView` has no `gtk-entry-select-on-focus`, so a plain `grab_focus`
            // selects nothing. `UNVERIFIED` against a real multi-line box
            // (docs/analysis/log-text-entry.md).
            self.editor_multiline.grab_focus();
        }
        (x, y, w, h)
    }
}
