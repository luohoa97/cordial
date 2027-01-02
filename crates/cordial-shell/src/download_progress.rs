//! The bar and status line shown while Cordial fetches the Roblox build. A
//! widget rather than a window: it replaces the button that was pressed.
//!
//! The bar is determinate against the server's `Content-Length` and pulses
//! without one rather than guess a denominator.

use libadwaita::gtk;
use libadwaita::gtk::glib;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use cordial_shell::i18n::{fill, tr, trn};

use cordial_update::provider;
use cordial_update::provider::Progress as Step;

const MIB: f64 = 1_048_576.0;

pub struct Meter {
    root: gtk::Box,
    bar: gtk::ProgressBar,
    status: gtk::Label,
    /// The file arriving and when its first byte did. Timed per file, so a slow provider
    /// lookup or the file before it does not drag the estimate down.
    transfer: RefCell<Option<(String, Instant)>>,
    pulse: RefCell<Option<glib::SourceId>>,
}

/// `1.2 GB`, `229 MB`, `812 kB`. Decimal units, because that is what a browser
/// and an ISP quote and the point of this line is to be comparable with those.
fn bytes(n: u64) -> String {
    let n = n as f64;
    if n >= 1e9 {
        format!("{:.1} GB", n / 1e9)
    } else if n >= 1e6 {
        format!("{:.0} MB", n / 1e6)
    } else {
        format!("{:.0} kB", n / 1e3)
    }
}

fn remaining(seconds: f64) -> String {
    if seconds < 10.0 {
        tr("a moment")
    } else if seconds < 60.0 {
        fill(&tr("{n} seconds"), &[("n", &((seconds / 5.0).round() as u64 * 5))])
    } else if seconds < 90.0 {
        tr("about a minute")
    } else {
        let n = (seconds / 60.0).round() as u64;
        fill(&trn("about {n} minute", "about {n} minutes", n), &[("n", &n)])
    }
}

impl Meter {
    /// A bar and a line, hidden until [`Meter::start`] is called.
    pub fn new() -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
        root.set_visible(false);

        let bar = gtk::ProgressBar::new();
        bar.set_hexpand(true);
        root.append(&bar);

        let status = gtk::Label::new(Some(""));
        status.add_css_class("dim-label");
        status.add_css_class("caption");
        status.set_wrap(true);
        status.set_justify(gtk::Justification::Center);
        root.append(&status);

        Rc::new(Meter { root, bar, status, transfer: RefCell::new(None), pulse: RefCell::new(None) })
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Show it, pulsing until the first byte arrives: a bar frozen at zero
    /// reads as a download that failed to start.
    pub fn start(&self) {
        self.root.set_visible(true);
        self.status.set_label(&tr("Starting…"));
        self.status.remove_css_class("error");
        self.transfer.take();
        if self.pulse.borrow().is_none() {
            let id = glib::timeout_add_local(std::time::Duration::from_millis(80), {
                let bar = self.bar.clone();
                move || {
                    bar.pulse();
                    glib::ControlFlow::Continue
                }
            });
            *self.pulse.borrow_mut() = Some(id);
        }
    }

    fn stop_pulsing(&self) {
        if let Some(id) = self.pulse.borrow_mut().take() {
            id.remove();
        }
    }

    pub fn step(&self, step: &Step) {
        match step {
            Step::Asking { .. } => {
                // The provider is not named. Which mirror answered is a fact
                // about Cordial's plumbing, and this line is being read by
                // somebody who wants their game.
                self.status.set_label(&tr("Looking for the latest build…"));
            }
            Step::Fetching { file, done, total } => {
                // `done` counts one file, and one job can fetch several.
                let mut transfer = self.transfer.borrow_mut();
                if transfer.as_ref().is_none_or(|(name, _)| name != file) {
                    *transfer = Some((file.clone(), Instant::now()));
                }
                let elapsed = transfer.as_ref().map(|(_, began)| began.elapsed().as_secs_f64()).unwrap_or_default();

                match total {
                    Some(total) if *total > 0 => {
                        self.stop_pulsing();
                        let fraction = (*done as f64 / *total as f64).clamp(0.0, 1.0);
                        self.bar.set_fraction(fraction);

                        let left = total.saturating_sub(*done);
                        let mut line = fill(
                            &tr("{percent}% — {done} of {total}, {left} to go"),
                            &[
                                ("percent", &format!("{:.0}", fraction * 100.0)),
                                ("done", &bytes(*done)),
                                ("total", &bytes(*total)),
                                ("left", &bytes(left)),
                            ],
                        );
                        // Only with a few seconds of sample: an early estimate
                        // can be off by an order of magnitude, which is worse
                        // than none.
                        if elapsed > 3.0 && *done > 0 {
                            let rate = *done as f64 / elapsed;
                            if rate > 1024.0 {
                                line.push('\n');
                                line.push_str(&fill(
                                    &tr("{speed} MB/s, {time} remaining"),
                                    &[
                                        ("speed", &format!("{:.1}", rate / MIB)),
                                        ("time", &remaining(left as f64 / rate)),
                                    ],
                                ));
                            }
                        }
                        self.status.set_label(&line);
                    }
                    // No declared length. Keep pulsing and count what has
                    // arrived, rather than inventing a denominator.
                    _ => self.status.set_label(&fill(&tr("{size} downloaded"), &[("size", &bytes(*done))])),
                }
            }
            Step::Verifying { .. } => {
                self.stop_pulsing();
                self.bar.set_fraction(1.0);
                // The file name is not shown: `split_config.x86_64.apk` is Cordial's vocabulary
                // rather than anybody else's.
                self.status.set_label(&tr("Checking it was signed by Roblox…"));
            }
        }
    }

    pub fn finish(&self, version: &str) {
        self.finish_with(&fill(&tr("Installed Roblox {version}"), &[("version", &version)]));
    }

    /// Done, with a line of the caller's own, for a job that is not a Roblox
    /// build such as a runtime update.
    pub fn finish_with(&self, text: &str) {
        self.stop_pulsing();
        self.bar.set_fraction(1.0);
        self.status.set_label(text);
    }

    /// Stopped by the user, so not styled as a failure. The bar is emptied,
    /// since a part-full one reads as still downloading, and a cancelled fetch
    /// removes what it wrote.
    pub fn stopped(&self) {
        self.stop_pulsing();
        self.bar.set_fraction(0.0);
        self.status.remove_css_class("error");
        self.status.set_label(&tr("Download stopped."));
    }

    /// A failure, said in full and left on screen. Logged here, not by each
    /// caller: most of them did not, and the reason was gone with the window.
    pub fn failed(&self, why: &str) {
        tracing::warn!(target: "update", "install failed: {}", loggable(why));
        log_cause(why);
        self.stop_pulsing();
        self.bar.set_fraction(0.0);
        self.status.set_label(why);
        self.status.add_css_class("error");
    }
}

/// An on-screen error as one log line: its first paragraph, since what follows a
/// blank line is advice. All of that paragraph, because "no source had a Roblox
/// build." puts each source's reason on a line of its own.
pub fn loggable(text: &str) -> String {
    text.split("\n\n").next().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A failed download or import for log reports, which leave `update` lines out (ADR-101).
pub fn log_cause(why: &str) {
    tracing::warn!(target: "launch", "a Roblox download or import failed ({})", cordial_host_core::cause::of(why));
}

/// Marks a header-button bar that has no denominator yet, so its tick callback
/// knows to pulse. A class rather than a field because the bar is the only state
/// there is: it lives as the button's child and goes when the icon comes back.
const PULSING: &str = "cordial-pulsing";

/// The header bar's update button becomes the bar while a download runs,
/// because the meter's window may be closed or never opened.
///
/// Stateless on purpose: the bar is the button's child, so `set_icon_name`
/// restores the icon, drops the child and ends its pulse callback.
pub fn show_on_button(button: &gtk::Button, step: Option<&Step>) {
    let bar = match button.child().and_downcast::<gtk::ProgressBar>() {
        Some(bar) => bar,
        None => {
            let bar = gtk::ProgressBar::new();
            bar.set_valign(gtk::Align::Center);
            bar.set_width_request(40);
            bar.add_css_class(PULSING);
            let last = std::cell::Cell::new(0i64);
            bar.add_tick_callback(move |bar, clock| {
                let now = clock.frame_time();
                if bar.has_css_class(PULSING) && now - last.get() > 80_000 {
                    last.set(now);
                    bar.pulse();
                }
                glib::ControlFlow::Continue
            });
            button.set_child(Some(&bar));
            bar
        }
    };
    let tooltip = match step {
        None => {
            bar.add_css_class(PULSING);
            tr("Starting the Roblox download…")
        }
        Some(Step::Asking { .. }) => {
            bar.add_css_class(PULSING);
            tr("Looking for the latest build…")
        }
        Some(Step::Fetching { done, total, .. }) => {
            if let Some(total) = total.filter(|t| *t > 0) {
                bar.remove_css_class(PULSING);
                bar.set_fraction((*done as f64 / total as f64).clamp(0.0, 1.0));
            } else {
                bar.add_css_class(PULSING);
            }
            button_tooltip(*done, *total)
        }
        Some(Step::Verifying { .. }) => {
            bar.remove_css_class(PULSING);
            bar.set_fraction(1.0);
            tr("Checking it was signed by Roblox…")
        }
    };
    button.set_tooltip_text(Some(&tooltip));
}

/// What hovering the button says mid-transfer. The same rule as the meter: a
/// percentage only against a length the server declared.
fn button_tooltip(done: u64, total: Option<u64>) -> String {
    match total {
        Some(total) if total > 0 => fill(
            &tr("Downloading Roblox: {percent}% of {total}"),
            &[
                ("percent", &format!("{:.0}", (done as f64 / total as f64).clamp(0.0, 1.0) * 100.0)),
                ("total", &bytes(total)),
            ],
        ),
        _ => fill(&tr("Downloading Roblox: {size} so far"), &[("size", &bytes(done))]),
    }
}

/// The meter in a row of its own, hidden until a download starts. The
/// `ListBoxRow` is hidden with the box, or an empty sliver row reads as a
/// double separator.
pub struct MeterRow {
    pub meter: Rc<Meter>,
    pub row: gtk::ListBoxRow,
}

impl MeterRow {
    pub fn new() -> Self {
        let meter = Meter::new();
        meter.widget().set_margin_top(12);
        meter.widget().set_margin_bottom(12);
        let row = gtk::ListBoxRow::builder().activatable(false).selectable(false).child(meter.widget()).build();
        row.set_visible(false);
        MeterRow { meter, row }
    }
}

/// The button on a download row: the download arrow, or Stop while this row's
/// download runs. `others_busy` greys it out, because downloads share the
/// store's staging directory and a second is refused by its lock anyway.
pub fn download_button(tooltip: &str, running: Option<Arc<provider::Cancel>>, others_busy: bool) -> gtk::Button {
    let (icon, tip) = match running {
        Some(_) => ("process-stop-symbolic", tr("Stop the download")),
        None => ("folder-download-symbolic", tooltip.to_owned()),
    };
    let button = gtk::Button::from_icon_name(icon);
    button.set_valign(gtk::Align::Center);
    button.add_css_class("flat");
    button.set_tooltip_text(Some(&tip));
    match running {
        Some(cancel) => {
            button.connect_clicked(move |b| {
                cancel.stop();
                b.set_sensitive(false);
            });
        }
        None => button.set_sensitive(!others_busy),
    }
    button
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The speed is this transfer's own: neither an earlier download in the same
    /// meter nor an earlier file of the same job counts towards it.
    #[test]
    #[ignore = "requires a GTK display"]
    fn each_transfer_is_timed_from_its_own_first_byte() {
        gtk::init().unwrap();
        let meter = Meter::new();
        let fetch = |file: &str| {
            meter.step(&Step::Fetching { file: file.into(), done: 50_000_000, total: Some(100_000_000) });
            meter.status.label().contains("MB/s")
        };
        let a_minute_passes = || {
            let mut transfer = meter.transfer.borrow_mut();
            let (_, began) = transfer.as_mut().unwrap();
            *began -= std::time::Duration::from_secs(60);
        };

        meter.start();
        assert!(!fetch("a.apk"), "no estimate from the first moment");
        a_minute_passes();
        assert!(fetch("a.apk"));
        assert!(!fetch("b.apk"), "the next file of the same job");
        a_minute_passes();
        meter.finish("1");
        meter.start();
        assert!(!fetch("b.apk"), "the same file downloaded again");
        meter.stop_pulsing();
    }

    #[test]
    fn the_button_gives_a_percentage_only_against_a_declared_length() {
        assert_eq!(button_tooltip(114_500_000, Some(229_000_000)), "Downloading Roblox: 50% of 229 MB");
        assert_eq!(button_tooltip(12_000_000, None), "Downloading Roblox: 12 MB so far");
        assert_eq!(button_tooltip(12_000_000, Some(0)), "Downloading Roblox: 12 MB so far");
    }

    #[test]
    fn a_failure_is_logged_on_one_line_with_its_reasons_and_without_the_advice() {
        let shown = "no source had a Roblox build.\n  mirror: HTTP 503\n  sober: not installed\n\nTry again later.";
        assert_eq!(loggable(shown), "no source had a Roblox build. mirror: HTTP 503 sober: not installed");
        assert_eq!(loggable(""), "");
    }

    #[test]
    fn sizes_read_the_way_a_download_is_usually_quoted() {
        assert_eq!(bytes(229_140_095), "229 MB");
        assert_eq!(bytes(1_500_000_000), "1.5 GB");
        assert_eq!(bytes(812_000), "812 kB");
    }

    /// **No false precision.** An estimate that says "3 minutes 47 seconds"
    /// is claiming a forecast from an average, and it will be wrong in a way
    /// the user can watch happen.
    #[test]
    fn the_estimate_gets_vaguer_as_it_gets_longer() {
        assert_eq!(remaining(4.0), "a moment");
        assert_eq!(remaining(32.0), "30 seconds");
        assert_eq!(remaining(70.0), "about a minute");
        assert_eq!(remaining(400.0), "about 7 minutes");
    }
}
