//! Roblox's release notes, so the header-bar button has something to show.
//!
//! Fetched whether or not there is an update, and it is the half of the check that works for the
//! Android build (see [`version`](crate::version)).
//!
//! They are DevForum (Discourse) topics, fetched as JSON by category slug
//! (`/c/updates/release-notes.json`) rather than numeric id, which a reorganisation could change.
//! **A topic must be fetched by slug and id:** `/t/4763851.json` answers 403,
//! `/t/release-notes-for-732/4763851.json` answers 200. That is routing, not permission.
//!
//! Entries are titled `Release Notes for NNN`, where `NNN` is the engine major (the `732` in
//! `0.732.23.7321040`); entries with no number are dropped.

use crate::http;
use crate::Unreachable;

/// The release-notes category, by slug.
pub const CATEGORY: &str = "https://devforum.roblox.com/c/updates/release-notes.json";

/// One published set of release notes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The engine major this announces: `732`.
    pub major: u32,
    pub title: String,
    pub id: u64,
    pub slug: String,
    /// ISO 8601, as Discourse gives it.
    pub created_at: String,
}

impl Release {
    /// The URL its body is fetched from. Slug and id both, because id alone is
    /// a 403.
    pub fn url(&self) -> String {
        format!("https://devforum.roblox.com/t/{}/{}.json", self.slug, self.id)
    }

    /// The URL to open in a browser, for the "read the rest" the popover will
    /// want. Same route without `.json`.
    pub fn web_url(&self) -> String {
        format!("https://devforum.roblox.com/t/{}/{}", self.slug, self.id)
    }
}

/// The body of one set of release notes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notes {
    pub title: String,
    pub created_at: String,
    /// Discourse's rendered HTML, as posted.
    pub html: String,
}

impl Notes {
    /// A plain-text rendering, for a label.
    ///
    /// **Not a sanitiser:** it drops tags and unescapes five entities. Never feed it to a widget
    /// that interprets markup; [`Release::web_url`] is the way to read the whole thing.
    pub fn text(&self) -> String {
        strip_tags(&self.html)
    }
}

/// Every release in the category listing, newest first.
pub fn releases() -> Result<Vec<Release>, Unreachable> {
    let value = http::get_json(CATEGORY)?;
    parse_releases(&value).map_err(|why| Unreachable::Malformed { url: CATEGORY.into(), why })
}

/// The newest one Roblox has published.
pub fn latest() -> Result<Release, Unreachable> {
    releases()?.into_iter().max_by_key(|r| r.major).ok_or(Unreachable::Malformed {
        url: CATEGORY.into(),
        why: "the release-notes category listed no topic titled \"Release Notes for <number>\"".into(),
    })
}

/// Fetch one release's body.
pub fn notes(release: &Release) -> Result<Notes, Unreachable> {
    let url = release.url();
    let value = http::get_json(&url)?;
    parse_notes(&value).map_err(|why| Unreachable::Malformed { url, why })
}

/// Read a Discourse category listing, sorted by major rather than in Discourse's order, which is
/// by activity. Split from the request so tests can pin it to an observed body.
pub fn parse_releases(value: &serde_json::Value) -> Result<Vec<Release>, String> {
    let topics = value
        .get("topic_list")
        .and_then(|l| l.get("topics"))
        .and_then(|t| t.as_array())
        .ok_or("no topic_list.topics array")?;

    let mut out: Vec<Release> = topics
        .iter()
        .filter_map(|t| {
            let title = t.get("title")?.as_str()?.to_string();
            let major = major_in_title(&title)?;
            Some(Release {
                major,
                title,
                id: t.get("id")?.as_u64()?,
                slug: t.get("slug")?.as_str()?.to_string(),
                created_at: t.get("created_at").and_then(|c| c.as_str()).unwrap_or_default().to_string(),
            })
        })
        .collect();
    if out.is_empty() {
        return Err(format!("{} topics were listed and none was titled \"Release Notes for <number>\"", topics.len()));
    }
    out.sort_by_key(|n| std::cmp::Reverse(n.major));
    Ok(out)
}

/// Read a Discourse topic.
pub fn parse_notes(value: &serde_json::Value) -> Result<Notes, String> {
    let html = value
        .get("post_stream")
        .and_then(|s| s.get("posts"))
        .and_then(|p| p.as_array())
        .and_then(|p| p.first())
        .and_then(|p| p.get("cooked"))
        .and_then(|c| c.as_str())
        .ok_or("no post_stream.posts[0].cooked")?;
    Ok(Notes {
        title: value.get("title").and_then(|t| t.as_str()).unwrap_or_default().to_string(),
        created_at: value.get("created_at").and_then(|t| t.as_str()).unwrap_or_default().to_string(),
        html: html.to_string(),
    })
}

/// `Release Notes for 732` -> `732`: the last run of digits, since the title's wording has varied.
fn major_in_title(title: &str) -> Option<u32> {
    title.split(|c: char| !c.is_ascii_digit()).rfind(|s| !s.is_empty()).and_then(|s| s.parse().ok())
}

// ------------------------------------------------- the Creator Hub docs table
//
// The DevForum post does not list what changed, so the changes come from the Creator Hub: read the
// per-deploy `"buildId"` out of `/docs/updates`, ask `_next/data/<buildId>/updates.json` for the
// navigation, and follow the entry labelled "Current release". Do not derive the page from the
// engine number (`release-notes-<major>` is a dead route). This is Next.js hydration data, not a
// public API, chosen over scraping rendered HTML
// ([ADR-015](../../../docs/adr/ADR-015-fetching-the-roblox-build.md)).

/// The Creator Hub's release-notes index. Fetched first, and only for its
/// build id — see the module section above for why a build id rather than an
/// engine number is the key everything else here runs on.
pub const DOCS_UPDATES_URL: &str = "https://create.roblox.com/docs/updates";

const DOCS_HOST: &str = "https://create.roblox.com/docs";

/// `https://create.roblox.com/docs/_next/data/<build_id><path>.json`, the props Next.js serves for
/// the site path `path`.
fn docs_data_url(build_id: &str, path: &str) -> String {
    format!("{DOCS_HOST}/_next/data/{build_id}{path}.json")
}

/// One row of a release page's table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub text: String,
    /// `Improvements` or `Fixes`, as Roblox groups them.
    pub kind: String,
    /// `Live` or `Pending`. Dated pages have only said `Live` since pending notes moved to
    /// `/updates/pending`; carried in case that changes back.
    pub status: String,
}

/// Which rule found the changelog, so a caller can say when it is showing a fallback rather than
/// Roblox's current release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocsSource {
    /// Roblox's navigation named this one "Current release" — the direct
    /// answer to "find the latest release", with no version comparison
    /// anywhere in reaching it.
    CurrentRelease,
    /// No entry is titled "Current release", so this is the newest `/updates/<date>` one.
    Newest { date: String },
}

/// Fetch and read what Roblox currently calls the latest release: the index for its build id, the
/// navigation for the "Current release" path (or the newest dated one), then that page.
pub fn docs_notes() -> Result<(DocsSource, Vec<Entry>), Unreachable> {
    let shell = http::get_text(DOCS_UPDATES_URL)?;
    let build_id = find_build_id(&shell).ok_or_else(|| Unreachable::Malformed {
        url: DOCS_UPDATES_URL.into(),
        why: "the page carried no buildId".into(),
    })?;

    let nav_url = docs_data_url(&build_id, "/updates");
    let nav = http::get_json(&nav_url)?;
    let (source, path) = pick_release(&nav).map_err(|why| Unreachable::Malformed { url: nav_url, why })?;

    let page_url = docs_data_url(&build_id, &path);
    let value = http::get_json(&page_url)?;
    let entries = parse_docs_notes(&value).map_err(|why| Unreachable::Malformed { url: page_url, why })?;
    Ok((source, entries))
}

/// The build id Next.js stamped on the shell page, by substring search: the rest of the 100 kB
/// `__NEXT_DATA__` blob would be discarded anyway.
fn find_build_id(html: &str) -> Option<String> {
    const NEEDLE: &str = "\"buildId\":\"";
    let start = html.find(NEEDLE)? + NEEDLE.len();
    let end = html[start..].find('"')?;
    Some(html[start..start + end].to_string())
}

/// Find "Current release" in the navigation, or the newest dated entry if
/// that label is gone.
fn pick_release(nav: &serde_json::Value) -> Result<(DocsSource, String), String> {
    let mut items = Vec::new();
    collect_nav_items(nav, &mut items);
    if items.is_empty() {
        return Err("no navigation item carried both a title and a path".into());
    }
    if let Some((_, path)) = items.iter().find(|(title, _)| *title == "Current release") {
        return Ok((DocsSource::CurrentRelease, (*path).to_string()));
    }
    // A renamed label is no reason to show nothing. `/updates/<date>` sorts as a plain string
    // because the date is fixed-width and year first.
    items
        .iter()
        .filter_map(|(_, path)| date_of_updates_path(path).map(|date| (date, *path)))
        .max_by_key(|(date, _)| date.clone())
        .map(|(date, path)| (DocsSource::Newest { date }, path.to_string()))
        .ok_or_else(|| "no entry titled \"Current release\" and no /updates/<date> entry either".into())
}

/// Every `{title, path}` pair in the navigation tree, at any depth: found by shape, since the
/// nesting is Roblox's to rearrange.
fn collect_nav_items<'a>(value: &'a serde_json::Value, out: &mut Vec<(&'a str, &'a str)>) {
    match value {
        serde_json::Value::Object(map) => {
            if let (Some(title), Some(path)) =
                (map.get("title").and_then(|v| v.as_str()), map.get("path").and_then(|v| v.as_str()))
            {
                out.push((title, path));
            }
            for v in map.values() {
                collect_nav_items(v, out);
            }
        }
        serde_json::Value::Array(items) => {
            for v in items {
                collect_nav_items(v, out);
            }
        }
        _ => {}
    }
}

/// `/updates/2026-08-24` -> `Some("2026-08-24")`; anything else is `None`, which keeps the
/// fallback off `/updates/pending`, whose entries have no `ReleaseNotesType` or `Status`.
fn date_of_updates_path(path: &str) -> Option<String> {
    let date = path.strip_prefix("/updates/")?;
    let bytes = date.as_bytes();
    let is_date = bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes.iter().enumerate().all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit());
    is_date.then(|| date.to_string())
}

/// Pull the entries out of one release page's data. Split from the request so tests can pin it to
/// an observed page.
pub fn parse_docs_notes(value: &serde_json::Value) -> Result<Vec<Entry>, String> {
    let mut out = Vec::new();
    collect_entries(value, &mut out);
    if out.is_empty() {
        return Err("no ReleaseNotesText entries were found in the page".into());
    }
    Ok(out)
}

/// Walk the blob for anything shaped like an entry. By shape, not path: the `pageProps` nesting is
/// the framework's, and it has already changed once. If the field names change,
/// [`parse_docs_notes`] fails loudly instead of showing an empty changelog.
fn collect_entries(value: &serde_json::Value, out: &mut Vec<Entry>) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(text) = map.get("ReleaseNotesText").and_then(|v| v.as_str()) {
                let text = markdown_to_pango(text);
                if !text.is_empty() {
                    out.push(Entry {
                        text,
                        kind: map.get("ReleaseNotesType").and_then(|v| v.as_str()).unwrap_or("Notes").to_string(),
                        status: map.get("Status").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
                    });
                }
            }
            for v in map.values() {
                collect_entries(v, out);
            }
        }
        serde_json::Value::Array(items) => {
            for v in items {
                collect_entries(v, out);
            }
        }
        _ => {}
    }
}

/// One note's text, as Pango markup for the label that shows it.
///
/// The notes are markdown and go through a real parser: pairing `**` by hand matched the stars in
/// `2 ** 8` and deleted what was between. Everything interpolated is escaped first, because it
/// comes off the network and a stray `<` would blank the changelog.
///
/// Code spans carry Roblox's link syntax (`Class.Decal.Rotation`, or `...Rotation|Rotation` with
/// the label after the pipe), which [`display_of`] reduces only inside a code span, so a literal
/// `` `**error-type**` `` survives.
pub fn markdown_to_pango(text: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

    let mut out = String::with_capacity(text.len());
    for event in Parser::new_ext(text, Options::empty()) {
        match event {
            Event::Text(t) => out.push_str(&escape(&t)),
            Event::Code(c) => {
                out.push_str("<tt>");
                out.push_str(&escape(&display_of(&c)));
                out.push_str("</tt>");
            }
            Event::Start(Tag::Strong) => out.push_str("<b>"),
            Event::End(TagEnd::Strong) => out.push_str("</b>"),
            Event::Start(Tag::Emphasis) => out.push_str("<i>"),
            Event::End(TagEnd::Emphasis) => out.push_str("</i>"),
            Event::Start(Tag::Strikethrough) => out.push_str("<s>"),
            Event::End(TagEnd::Strikethrough) => out.push_str("</s>"),
            // A note is one paragraph. Anything block-level collapses to a
            // space rather than a newline, because these are bullet items in a
            // list this crate is building itself.
            Event::SoftBreak | Event::HardBreak => out.push(' '),
            Event::End(TagEnd::Paragraph) => out.push(' '),
            // Raw HTML is shown as its characters: dropping it leaves a hole in the sentence, and
            // interpreting it would let a fetched string choose the widget's markup.
            Event::Html(h) | Event::InlineHtml(h) => out.push_str(&escape(&h)),
            // Links keep their words and lose their destination: the window has
            // no browser in it and a bare URL in a bullet is noise.
            _ => {}
        }
    }
    out.trim().to_string()
}

/// The three characters Pango's parser treats as markup.
///
/// `&` first, or the escapes introduced by the other two get escaped again.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// `Class.Decal.Rotation|Rotation` -> `Rotation`; `Class.Decal` -> `Decal`.
fn display_of(reference: &str) -> String {
    if let Some((_, label)) = reference.split_once('|') {
        return label.to_string();
    }
    // Only the documented prefixes are unwrapped. A backticked `true` or a bare
    // code sample has no dots to strip and must survive untouched.
    const PREFIXES: [&str; 6] = ["Class.", "Enum.", "Datatype.", "Global.", "Library.", "Property."];
    if PREFIXES.iter().any(|p| reference.starts_with(p))
        && let Some(last) = reference.rsplit('.').next()
    {
        return last.to_string();
    }
    reference.to_string()
}

/// The table as Pango markup, grouped as Roblox groups it: Improvements then Fixes, `Pending`
/// marked because that note is not in the build you can run now.
///
/// The result must go to a label with `use_markup` set.
pub fn render_entries(entries: &[Entry]) -> String {
    let mut out = String::new();
    let mut kinds: Vec<&str> = Vec::new();
    for e in entries {
        if !kinds.contains(&e.kind.as_str()) {
            kinds.push(&e.kind);
        }
    }
    // Improvements before Fixes when both are present, and anything Roblox adds
    // later after them in the order it arrived, rather than dropped.
    kinds.sort_by_key(|k| match *k {
        "Improvements" => 0,
        "Fixes" => 1,
        _ => 2,
    });

    for kind in kinds {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("<b>{}</b>\n", escape(kind)));
        for e in entries.iter().filter(|e| e.kind == kind) {
            if e.status.eq_ignore_ascii_case("Live") || e.status.is_empty() {
                out.push_str(&format!("  • {}\n", e.text));
            } else {
                out.push_str(&format!("  • {} <i>({})</i>\n", e.text, escape(&e.status)));
            }
        }
    }
    out.trim_end().to_string()
}

/// Tags out, the five XML entities back in.
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut depth = 0usize;
    for c in html.chars() {
        match c {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    let out = out
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    // Discourse emits a `<br>` per line, so what is left is a run of blank
    // lines where the markup was.
    out.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests;
