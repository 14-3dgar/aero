//! The address bar: a one-line text editor and the parsing of what was
//! typed into a location.
use super::{Location, local_document};
use std::path::PathBuf;

/// Single-line text with a caret and a selection (`anchor`..`caret`, byte
/// offsets on char boundaries).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct LineEdit {
    pub(super) text: String,
    pub(super) caret: usize,
    pub(super) anchor: usize,
}

impl LineEdit {
    /// `text`, all selected (as an address bar is when it gets focus).
    pub(super) fn selected(text: String) -> Self {
        Self {
            caret: text.len(),
            anchor: 0,
            text,
        }
    }
    pub(super) fn selection(&self) -> std::ops::Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    pub(super) fn selected_text(&self) -> &str {
        &self.text[self.selection()]
    }
    /// Replaces the selection with `text` (control characters dropped).
    pub(super) fn insert(&mut self, text: &str) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        let range = self.selection();
        self.text.replace_range(range.clone(), &text);
        self.caret = range.start + text.len();
        self.anchor = self.caret;
    }
    /// Deletes the selection, or the character before (`forward`: after)
    /// the caret.
    pub(super) fn delete(&mut self, forward: bool) {
        if self.anchor == self.caret {
            self.caret = if forward {
                self.next(self.caret)
            } else {
                self.previous(self.caret)
            };
        }
        self.insert("");
    }
    /// Moves the caret one character (or to an end); `extend` keeps the
    /// selection's anchor.
    pub(super) fn move_to(&mut self, motion: Motion, extend: bool) {
        let collapsing = !extend && self.anchor != self.caret;
        self.caret = match motion {
            Motion::Left if collapsing => self.selection().start,
            Motion::Right if collapsing => self.selection().end,
            Motion::Left => self.previous(self.caret),
            Motion::Right => self.next(self.caret),
            Motion::Start => 0,
            Motion::End => self.text.len(),
        };
        if !extend {
            self.anchor = self.caret;
        }
    }
    pub(super) fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }
    fn previous(&self, at: usize) -> usize {
        self.text[..at]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }
    fn next(&self, at: usize) -> usize {
        self.text[at..]
            .chars()
            .next()
            .map_or(at, |c| at + c.len_utf8())
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Motion {
    Left,
    Right,
    Start,
    End,
}

/// What an address typed into the bar names: a web URL (`http(s):`, or a
/// host name such as `example.com` or `localhost:8000`), or a local file
/// (a `file:` URL or a path, absolute or from the working directory). A
/// file comes with its directory, which becomes the root its links and
/// subresources must stay in.
pub(super) fn parse(text: &str) -> anyhow::Result<(Location, Option<PathBuf>)> {
    let text = text.trim();
    anyhow::ensure!(!text.is_empty(), "type an address");
    if aero::net::is_network_url(text) {
        return Ok((Location::Web(text.to_owned()), None));
    }
    let local = text.starts_with("file:")
        || text.starts_with(['/', '.', '~'])
        || std::path::Path::new(text.split(['?', '#']).next().unwrap_or(text)).exists();
    if local {
        let text = match text.strip_prefix("~/") {
            Some(rest) => {
                let home = std::env::var_os("HOME")
                    .ok_or_else(|| anyhow::anyhow!("no home directory for {text}"))?;
                PathBuf::from(home)
                    .join(rest)
                    .to_string_lossy()
                    .into_owned()
            }
            None => text.to_owned(),
        };
        let (path, suffix) = local_document(&text)?;
        let path = path
            .canonicalize()
            .map_err(|error| anyhow::anyhow!("open {}: {error}", path.display()))?;
        anyhow::ensure!(path.is_file(), "{} is not a file", path.display());
        let root = path.parent().map(PathBuf::from);
        return Ok((Location::File(path, suffix), root));
    }
    let host = text.split(['/', '?', '#']).next().unwrap_or(text);
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    anyhow::ensure!(
        !text.contains(char::is_whitespace) && (name.contains('.') || name == "localhost"),
        "not an address: {text}"
    );
    // Local servers rarely have certificates.
    let local_host = name == "localhost" || name.parse::<std::net::IpAddr>().is_ok();
    let scheme = if local_host { "http" } else { "https" };
    let url = format!("{scheme}://{text}");
    anyhow::ensure!(aero::net::is_network_url(&url), "not an address: {text}");
    Ok((Location::Web(url), None))
}

/// What typed text opens: its address, else a web search for it (text
/// that names a local path stays an error when the file is missing).
pub(super) fn parse_or_search(text: &str) -> anyhow::Result<(Location, Option<PathBuf>)> {
    match parse(text) {
        Ok(parsed) => Ok(parsed),
        Err(error) if text.trim().is_empty() || text.trim().starts_with(['/', '.', '~']) => {
            Err(error)
        }
        Err(_) if text.trim().starts_with("file:") => parse(text),
        Err(_) => Ok((Location::Web(search_url(text.trim())), None)),
    }
}

/// The search engine's URL for `query`: `AERO_SEARCH_URL` (with `%s` for
/// the query), else DuckDuckGo.
pub(super) fn search_url(query: &str) -> String {
    let template = std::env::var("AERO_SEARCH_URL")
        .ok()
        .filter(|template| template.contains("%s"))
        .unwrap_or_else(|| "https://duckduckgo.com/?q=%s".into());
    let query: String = url::form_urlencoded::byte_serialize(query.as_bytes()).collect();
    template.replace("%s", &query)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_edits_insert_delete_and_move_by_characters() {
        let mut edit = LineEdit::selected("héllo".into());
        assert_eq!(edit.selected_text(), "héllo");
        edit.move_to(Motion::Left, false);
        assert_eq!((edit.caret, edit.anchor), (0, 0));
        edit.move_to(Motion::Right, false);
        edit.move_to(Motion::Right, true);
        assert_eq!(edit.selected_text(), "é");
        edit.insert("e\n");
        assert_eq!(edit.text, "hello");
        edit.delete(false);
        assert_eq!((edit.text.as_str(), edit.caret), ("hllo", 1));
        edit.move_to(Motion::End, false);
        edit.delete(true);
        assert_eq!(edit.text, "hllo");
        edit.select_all();
        edit.insert("x");
        assert_eq!((edit.text.as_str(), edit.caret), ("x", 1));
    }

    #[test]
    fn addresses_name_web_pages_and_local_files() {
        let web = |text: &str| match parse(text).unwrap() {
            (Location::Web(url), None) => url,
            other => panic!("{other:?}"),
        };
        assert_eq!(web("https://example.com/a"), "https://example.com/a");
        assert_eq!(web(" example.com/a?b "), "https://example.com/a?b");
        assert_eq!(web("localhost:8000"), "http://localhost:8000");
        assert_eq!(web("127.0.0.1/x"), "http://127.0.0.1/x");
        assert!(parse("two words").is_err());
        assert!(parse("plainword").is_err());
        assert!(parse("").is_err());
        let file = std::env::current_exe().unwrap();
        let (location, root) = parse(&format!("{}?q=1", file.display())).unwrap();
        assert_eq!(
            location,
            Location::File(file.canonicalize().unwrap(), "?q=1".into())
        );
        assert_eq!(root.as_deref(), file.canonicalize().unwrap().parent());
        // Words that are no address search the web.
        match parse_or_search("two words").unwrap() {
            (Location::Web(url), None) => assert!(url.ends_with("?q=two+words"), "{url}"),
            other => panic!("{other:?}"),
        }
        assert!(parse_or_search("/no/such/file.html").is_err());
    }
}
