//! One dropdown (**Auto update**: in the background, ask, or manual) and one toggle
//! (**Download on metered connection**).
//!
//! There is one connection switch because NetworkManager's `Metered` asks one question: who pays
//! for the bytes. A second Wi-Fi switch governed the same bit, and with both off nothing could ever
//! download. Do not reintroduce it.
//!
//! NetworkManager's two guesses count as metered, and an ordinary desktop may well answer with a
//! guess, so the default settings hold a download there. Reading a guess as cheap spends a data
//! allowance on 115 MB nobody asked for; the other mistake costs a button press.
//!
//! [`UpdateSettings::plan`] maps every combination to exactly one [`Plan`]. Nothing here is GTK:
//! the shell binds an `AdwComboRow` to [`Automatic::index`], so that position is all the two files
//! must agree on.

use crate::metered::Metered;
use serde::{Deserialize, Serialize};

/// What Cordial does about updates without being asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Automatic {
    /// Check, and fetch what it finds, subject to [`DownloadOn`].
    Background,
    /// Check, and when Cordial starts with an update waiting, open the changelog
    /// and wait to be told. A dialog on launch rather than a badge: the point of
    /// asking is that somebody is asked.
    Ask,
    /// No check of any kind without a button being pressed. Manual, not "disabled": the
    /// header-bar button still checks on demand.
    Manual,
}

impl Default for Automatic {
    /// Background, because Roblox refuses old builds server-side. Safe as a default only because
    /// [`DownloadOn`] leaves the metered switch off.
    fn default() -> Self {
        Automatic::Background
    }
}

impl Automatic {
    /// Order matches the `AdwComboRow` model in the shell.
    pub fn index(self) -> u32 {
        match self {
            Automatic::Background => 0,
            Automatic::Ask => 1,
            Automatic::Manual => 2,
        }
    }

    pub fn from_index(index: u32) -> Self {
        match index {
            0 => Automatic::Background,
            1 => Automatic::Ask,
            _ => Automatic::Manual,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Automatic::Background => "Update in background",
            Automatic::Ask => "Ask",
            Automatic::Manual => "Manual",
        }
    }
}

/// Which connections a download may use. Off means a metered link waits for an unmetered one; on
/// means the connection is not consulted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "kebab-case")]
pub struct DownloadOn {
    /// *Download on metered connection.* Off by default, for the reason in the module
    /// documentation.
    pub metered: bool,
}

/// All three controls. Serialised into whatever document the shell keeps its own
/// preferences in; nothing here reads or writes a file, because where Cordial's
/// settings live is `shell_config`'s answer and ADR-013's, not this crate's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct UpdateSettings {
    pub automatic: Automatic,
    pub download_on: DownloadOn,
}

/// What should happen on launch, given the settings and the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Check in the background and fetch whatever it finds.
    CheckAndDownload,
    /// Check in the background, then wait to be asked. `why` is `Some` when the connection is the
    /// reason rather than the mode, so the button can say which.
    CheckAndAsk { why: Option<String> },
    /// No request of any kind. The button offers a manual check.
    DoNotCheck,
}

impl UpdateSettings {
    pub fn plan(self, metered: Metered) -> Plan {
        match self.automatic {
            Automatic::Manual => Plan::DoNotCheck,
            Automatic::Ask => Plan::CheckAndAsk { why: None },
            Automatic::Background => match self.may_download(metered) {
                Ok(()) => Plan::CheckAndDownload,
                Err(why) => Plan::CheckAndAsk { why: Some(why) },
            },
        }
    }

    /// Whether the download may run now, or a sentence saying why not: it reaches the user, and
    /// [`Metered::describe`] says which of NetworkManager's answers it was.
    pub fn may_download(self, metered: Metered) -> Result<(), String> {
        // The switch is only about spending a data allowance, so an unmetered link is never in
        // question.
        if !metered.is_metered() {
            return Ok(());
        }
        if self.download_on.metered {
            return Ok(());
        }
        Err(format!("{}, and Download on metered connection is off.", metered.describe()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_the_ones_the_design_names() {
        let s = UpdateSettings::default();
        assert!(!s.download_on.metered, "a data allowance is not the default to spend");
        assert_eq!(s.automatic, Automatic::Background);
    }

    #[test]
    fn manual_means_no_request_whatever_the_network_is() {
        // Manual is about background network use, so an unmetered connection must not override it.
        let s = UpdateSettings { automatic: Automatic::Manual, download_on: DownloadOn { metered: true } };
        assert_eq!(s.plan(Metered::No), Plan::DoNotCheck);
        assert_eq!(s.plan(Metered::Yes), Plan::DoNotCheck);
    }

    #[test]
    fn background_over_a_metered_connection_waits_and_says_why() {
        // Still checking, not yet downloading, and naming which of the four
        // answers it got.
        let s = UpdateSettings::default();
        match s.plan(Metered::GuessYes) {
            Plan::CheckAndAsk { why: Some(why) } => {
                assert!(why.contains("Download on metered connection"), "{why}");
                // Which of the four answers it got, without the hedge being
                // dropped: guess-yes is a guess and saying so flatly is what
                // makes somebody on a wired desktop think Cordial is wrong.
                assert!(why.contains("looks metered"), "{why}");
            }
            other => panic!("expected a reason, got {other:?}"),
        }
    }

    #[test]
    fn off_means_wait_for_an_unmetered_link_rather_than_never() {
        // No settings state refuses for ever: off holds a download on a metered link only.
        let s = UpdateSettings { automatic: Automatic::Background, download_on: DownloadOn { metered: false } };
        assert!(s.may_download(Metered::Yes).is_err());
        assert!(s.may_download(Metered::GuessYes).is_err());
        assert!(s.may_download(Metered::GuessNo).is_err(), "a guess is metered");
        assert!(s.may_download(Metered::Unknown).is_err(), "unknown is metered");
        // The one answer that releases it, and the reason the switch is not
        // called Never.
        assert_eq!(s.may_download(Metered::No), Ok(()));
    }

    #[test]
    fn background_over_an_unmetered_connection_downloads() {
        assert_eq!(UpdateSettings::default().plan(Metered::No), Plan::CheckAndDownload);
    }

    #[test]
    fn turning_the_switch_on_stops_the_connection_being_consulted() {
        let anywhere = UpdateSettings { automatic: Automatic::Background, download_on: DownloadOn { metered: true } };
        for metered in [Metered::No, Metered::Yes, Metered::GuessNo, Metered::GuessYes, Metered::Unknown] {
            assert_eq!(anywhere.plan(metered), Plan::CheckAndDownload, "{metered:?}");
        }
    }

    #[test]
    fn a_guess_is_metered_and_holds_the_download() {
        // An ordinary desktop on a LAN can answer guess-no, which is metered, so the defaults hold
        // the download there. Without this, guesses could quietly go the way they lean.
        let s = UpdateSettings::default();
        assert!(s.may_download(Metered::GuessNo).is_err());
    }

    #[test]
    fn asking_first_is_not_overridden_by_a_cheap_connection() {
        let s = UpdateSettings { automatic: Automatic::Ask, download_on: DownloadOn { metered: true } };
        assert_eq!(s.plan(Metered::No), Plan::CheckAndAsk { why: None });
    }

    #[test]
    fn every_setting_combination_has_exactly_one_plan() {
        // A new control has to be given a meaning here for every combination.
        for automatic in [Automatic::Background, Automatic::Ask, Automatic::Manual] {
            for metered_switch in [true, false] {
                for metered in [Metered::No, Metered::Yes, Metered::GuessNo, Metered::GuessYes, Metered::Unknown] {
                    let s = UpdateSettings { automatic, download_on: DownloadOn { metered: metered_switch } };
                    // Total: no panic, no "undefined" arm to fall into.
                    let _ = s.plan(metered);
                }
            }
        }
    }

    #[test]
    fn the_combo_indices_round_trip() {
        for a in [Automatic::Background, Automatic::Ask, Automatic::Manual] {
            assert_eq!(Automatic::from_index(a.index()), a);
        }
    }

    #[test]
    fn the_third_option_is_named_manual_rather_than_disabled() {
        // The word is the setting's meaning. Manual turns off every automatic
        // behaviour and leaves the header-bar button checking on demand;
        // "Disabled" would claim the feature was gone.
        assert_eq!(Automatic::Manual.label(), "Manual");
        assert_eq!(Automatic::Background.label(), "Update in background");
        assert_eq!(Automatic::Ask.label(), "Ask");
    }

    #[test]
    fn the_stored_form_survives_a_round_trip_and_an_absent_key() {
        let s = UpdateSettings { automatic: Automatic::Ask, download_on: DownloadOn { metered: true } };
        let text = serde_json::to_string(&s).unwrap();
        assert!(text.contains("\"ask\""), "{text}");
        assert_eq!(serde_json::from_str::<UpdateSettings>(&text).unwrap(), s);
        // A settings file written before this existed must not refuse to load.
        assert_eq!(serde_json::from_str::<UpdateSettings>("{}").unwrap(), UpdateSettings::default());
        // Nor one written while the switches were still a single enum.
        assert_eq!(
            serde_json::from_str::<UpdateSettings>(r#"{"automatic":"manual"}"#).unwrap().automatic,
            Automatic::Manual
        );
    }
}
