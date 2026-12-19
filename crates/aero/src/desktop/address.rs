//! The address bar: a one-line text editor and the parsing of what was
//! typed into a location.
use super::{Location, local_document};
use std::path::PathBuf;

/// Single-line text with a caret, selection (`anchor`..`caret`, byte
/// offsets on char boundaries), and undo/redo history.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct LineEdit {
    pub(super) text: String,
    pub(super) caret: usize,
    pub(super) anchor: usize,
    undo: Vec<(String, usize, usize)>,
    redo: Vec<(String, usize, usize)>,
}

const MAX_UNDO: usize = 64;

impl LineEdit {
    /// `text`, all selected (as an address bar is when it gets focus).
    pub(super) fn selected(text: String) -> Self {
        Self {
            caret: text.len(),
            anchor: 0,
            text,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }
    pub(super) fn selection(&self) -> std::ops::Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    pub(super) fn selected_text(&self) -> &str {
        &self.text[self.selection()]
    }
    fn push_undo(&mut self) {
        let snapshot = (self.text.clone(), self.caret, self.anchor);
        if self.undo.last().is_some_and(|last| last.0 == snapshot.0) {
            return;
        }
        if self.undo.len() >= MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(snapshot);
        self.redo.clear();
    }
    /// Replaces the selection with `text` (control characters dropped).
    pub(super) fn insert(&mut self, text: &str) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        let range = self.selection();
        if range.is_empty() && text.is_empty() {
            return;
        }
        self.push_undo();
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
    /// Deletes the selection, or one word before (`forward`: after) the caret.
    pub(super) fn delete_word(&mut self, forward: bool) {
        if self.anchor == self.caret {
            self.caret = if forward {
                self.word_right(self.caret)
            } else {
                self.word_left(self.caret)
            };
        }
        self.insert("");
    }
    /// Moves the caret one character, word, or to an end; `extend` keeps the
    /// selection's anchor.
    pub(super) fn move_to(&mut self, motion: Motion, extend: bool) {
        let collapsing = !extend && self.anchor != self.caret;
        self.caret = match motion {
            Motion::Left if collapsing => self.selection().start,
            Motion::Right if collapsing => self.selection().end,
            Motion::Left => self.previous(self.caret),
            Motion::Right => self.next(self.caret),
            Motion::WordLeft => self.word_left(self.caret),
            Motion::WordRight => self.word_right(self.caret),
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
    pub(super) fn undo(&mut self) -> bool {
        let Some((text, caret, anchor)) = self.undo.pop() else {
            return false;
        };
        self.redo.push((self.text.clone(), self.caret, self.anchor));
        self.text = text;
        self.caret = caret;
        self.anchor = anchor;
        true
    }
    pub(super) fn redo(&mut self) -> bool {
        let Some((text, caret, anchor)) = self.redo.pop() else {
            return false;
        };
        self.undo.push((self.text.clone(), self.caret, self.anchor));
        self.text = text;
        self.caret = caret;
        self.anchor = anchor;
        true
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
    fn word_left(&self, at: usize) -> usize {
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let mut iter = self.text[..at].char_indices().rev().peekable();
        // Skip non-word characters first, then consume the preceding word.
        while iter.peek().is_some_and(|&(_, c)| !is_word(c)) {
            iter.next();
        }
        let mut pos = iter.peek().map_or(0, |&(i, c)| i + c.len_utf8());
        for (i, c) in iter {
            if !is_word(c) {
                break;
            }
            pos = i;
        }
        pos
    }
    fn word_right(&self, at: usize) -> usize {
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let mut iter = self.text[at..].char_indices().peekable();
        // Skip non-word characters first, then consume the following word.
        while iter.peek().is_some_and(|&(_, c)| !is_word(c)) {
            iter.next();
        }
        let mut pos = at;
        for (i, c) in iter {
            if !is_word(c) {
                return at + i;
            }
            pos = at + i + c.len_utf8();
        }
        if pos == at {
            self.text.len()
        } else {
            pos
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    Start,
    End,
}

fn has_local_document_extension(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".html", ".htm", ".xhtml", ".svg", ".xml", ".txt", ".md", ".pdf", ".png", ".jpg", ".jpeg",
        ".webp", ".gif",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

/// What an address typed into the bar names: a web URL (`http(s):`, or a
/// host name such as `example.com` or `localhost:8000`), or a local file
/// (a `file:` URL or a path, absolute or from the working directory). A
/// file comes with its directory, which becomes the root its links and
/// subresources must stay in.
pub(super) fn parse(text: &str) -> anyhow::Result<(Location, Option<PathBuf>)> {
    let text = text.trim();
    anyhow::ensure!(!text.is_empty(), "type an address");
    if text.eq_ignore_ascii_case("about:blank") || text.eq_ignore_ascii_case("about:newtab") {
        return Ok((Location::Blank, None));
    }
    if aero::net::is_network_url(text) {
        return Ok((Location::Web(text.to_owned()), None));
    }
    let path_part = text.split(['?', '#']).next().unwrap_or(text);
    let explicit_local = text.starts_with("file:") || text.starts_with(['/', '.', '~']);
    let local = explicit_local
        || ((path_part.contains('/') || has_local_document_extension(path_part))
            && std::path::Path::new(path_part).is_file());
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
    // Support bracketed IPv6 literals like `[::1]:8000` as well as IPv4 / hostnames.
    let (name, is_ipv6) = if let Some(rest) = host.strip_prefix('[') {
        let Some((ipv6, tail)) = rest.split_once(']') else {
            anyhow::bail!("not an address: {text}");
        };
        let valid_tail = tail.is_empty()
            || tail
                .strip_prefix(':')
                .is_some_and(|port| !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()));
        anyhow::ensure!(valid_tail, "not an address: {text}");
        (ipv6, true)
    } else {
        (host.rsplit_once(':').map_or(host, |(name, _)| name), false)
    };
    let is_ip = name.parse::<std::net::IpAddr>().is_ok();
    anyhow::ensure!(
        !text.contains(char::is_whitespace)
            && ((is_ipv6 && is_ip) || (!is_ipv6 && (name.contains('.') || name == "localhost"))),
        "not an address: {text}"
    );
    // Local servers rarely have certificates.
    let local_host = name == "localhost" || is_ip;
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
        assert_eq!(web("[::1]:8000/test"), "http://[::1]:8000/test");
        assert_eq!(parse("about:blank").unwrap(), (Location::Blank, None));
        assert_eq!(parse("about:newtab").unwrap(), (Location::Blank, None));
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

    #[test]
    fn line_edit_word_motion_delete_and_undo_redo() {
        let mut edit = LineEdit::selected("https://example.com/foo/bar".into());
        edit.move_to(Motion::End, false);
        edit.move_to(Motion::WordLeft, false);
        assert_eq!(&edit.text[edit.caret..], "bar");
        edit.move_to(Motion::WordLeft, true);
        assert_eq!(edit.selected_text(), "foo/");
        edit.delete_word(false);
        assert_eq!(edit.text, "https://example.com/bar");
        edit.delete_word(false);
        assert_eq!(edit.text, "https://example.bar");
        assert!(edit.undo());
        assert_eq!(edit.text, "https://example.com/bar");
        assert!(edit.redo());
        assert_eq!(edit.text, "https://example.bar");
    }
}
