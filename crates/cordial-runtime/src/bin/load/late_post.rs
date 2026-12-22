//! The late `nativePostClientSettingsLoadedInitialization3` call.

/// `CORDIAL_POST_ASYNC`: make the late post from a thread of its own (#92).
/// Read as a switch, not as "set at all", so `CORDIAL_POST_ASYNC=0` means off.
pub(crate) fn post_async() -> bool {
    switch_on(std::env::var("CORDIAL_POST_ASYNC").ok().as_deref())
}

pub(crate) fn switch_on(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), None | Some("") | Some("0") | Some("off") | Some("false") | Some("no"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn zero_and_off_mean_off() {
        for v in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no")] {
            assert!(!super::switch_on(v), "{v:?} must be off");
        }
        for v in [Some("1"), Some("on"), Some("yes")] {
            assert!(super::switch_on(v), "{v:?} must be on");
        }
    }
}
