//! `DeployHistory.txt`: the CDN's public log of every build it has published,
//! read for the Versions list.
//!
//! **It cannot list old macOS builds you could download.** Measured on
//! 2026-12-18: the file runs from 2011 to today, and its entries stopped
//! carrying an archive key in March 2026 -- later lines read `version-hidden`
//! (142 of them), so no URL can be made from them. Before that a line names the
//! key and the archive URL can be built. So the downloadable set is the current
//! build from [`super::latest_player`], builds already kept in the store, and
//! the keyed tail before March 2026. Those keys still serve: a ranged GET for
//! the 0.711 and 0.712 archives answered 206 on `setup.rbxcdn.com` on
//! 2026-12-18, so an older build can be fetched by key. Nothing in the shell
//! lists them yet; `docs/cordial-rosemary.md` says what is offered.

/// One published build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub studio: bool,
    /// `None` for `version-hidden`.
    pub upload: Option<String>,
    /// `0.751.0.7511587`, from the `git hash` field, which is the dotted form.
    pub version: String,
}

fn upload_of(token: &str) -> Option<Option<String>> {
    if token == "version-hidden" {
        return Some(None);
    }
    let hex = token.strip_prefix("version-")?;
    (!hex.is_empty() && hex.len() <= 32 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| Some(token.to_string()))
}

/// Parse the lines that name a client or Studio build; anything else (the
/// 2011-era `New Client <hash>at ...` lines, blanks) is skipped.
pub fn parse(text: &str) -> Vec<Entry> {
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("New ")?;
            let (kind, rest) = rest.split_once(' ')?;
            let studio = match kind {
                "Client" => false,
                "Studio" => true,
                _ => return None,
            };
            let (token, _) = rest.split_once(' ')?;
            let upload = upload_of(token)?;
            let version = line.split("git hash: ").nth(1)?.split_whitespace().next()?.to_string();
            let dotted = !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit() || b == b'.');
            dotted.then_some(Entry { studio, upload, version })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
New Client f3fe049c277a40d79aa90fb2286f0145at 3/10/2011 1:53:57 PM, file verion: 0, 35, 0, 133...Done!
New Studio version-116de7d78f0a4c77 at 3/10/2026 8:01:02 AM, file version: 0, 712, 0, 7120913, git hash: 0.712.0.7120913 ...Done!

New Client version-32eefca77f3c4d1f at 3/11/2026 2:06:15 PM, file version: 0,712,0,7120919, git hash: 0.712.0.7120919 ...Done!
New Client version-hidden at 12/14/2026 1:44:18 PM, file version: 0,751,0,7511587, git hash: 0.751.0.7511587 ...Done!
";

    #[test]
    fn keyed_and_hidden_lines_parse_and_old_formats_are_skipped() {
        let e = parse(SAMPLE);
        assert_eq!(e.len(), 3);
        assert_eq!(
            e[0],
            Entry { studio: true, upload: Some("version-116de7d78f0a4c77".into()), version: "0.712.0.7120913".into() }
        );
        assert_eq!(e[1].upload.as_deref(), Some("version-32eefca77f3c4d1f"));
        assert_eq!(e[2], Entry { studio: false, upload: None, version: "0.751.0.7511587".into() });
    }

    #[test]
    fn a_hostile_line_yields_nothing() {
        assert!(parse("New Client version-../../x at 1, git hash: 1.2 ...\nNew Evil version-ab at 1, git hash: 1.2\n")
            .is_empty());
    }
}
