//! CSS Grid Layout values: track lists, template areas and line placement.
use crate::values::{ComputedLengthPercentage, LengthContext, LengthPercentage, ParseResult, err};
use cssparser::{Parser, Token, match_ignore_ascii_case};
use std::sync::Arc;

/// One side of a track sizing function.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Breadth<L> {
    Length(L),
    Fr(f32),
    Auto,
    MinContent,
    MaxContent,
}

/// `minmax(min, max)`; plain sizes are normalized (`1fr` → `minmax(auto, 1fr)`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackSize<L> {
    pub min: Breadth<L>,
    pub max: Breadth<L>,
    /// `fit-content(limit)`: max is max-content clamped to the limit.
    pub fit_content: Option<L>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoRepeat {
    Fill,
    Fit,
}

/// A track list with line names (`names[i]` precedes track i; the last entry follows the final track).
#[derive(Clone, Debug, PartialEq)]
pub struct TrackList<L> {
    pub tracks: Vec<TrackSize<L>>,
    pub names: Vec<Vec<String>>,
    /// `repeat(auto-fill|auto-fit, …)` inserted at `index` in `tracks`.
    pub auto_repeat: Option<(AutoRepeat, usize, Vec<TrackSize<L>>)>,
}

impl<L> Default for TrackList<L> {
    fn default() -> Self {
        Self {
            tracks: Vec::new(),
            names: vec![Vec::new()],
            auto_repeat: None,
        }
    }
}

pub type SpecifiedTrackList = TrackList<LengthPercentage>;
pub type ComputedTrackList = TrackList<ComputedLengthPercentage>;

fn parse_breadth<'i>(
    input: &mut Parser<'i>,
    allow_fr: bool,
) -> ParseResult<Breadth<LengthPercentage>> {
    if let Ok(lp) = input.try_parse(|i| LengthPercentage::parse(i, false)) {
        return Ok(Breadth::Length(lp));
    }
    match input.next()?.clone() {
        Token::Dimension { value, unit, .. }
            if allow_fr && unit.eq_ignore_ascii_case("fr") && value >= 0.0 =>
        {
            Ok(Breadth::Fr(value))
        }
        Token::Ident(ident) => Ok(match_ignore_ascii_case! { &ident,
            "auto" => Breadth::Auto,
            "min-content" => Breadth::MinContent,
            "max-content" => Breadth::MaxContent,
            _ => return Err(err()),
        }),
        _ => Err(err()),
    }
}

fn parse_track_size<'i>(input: &mut Parser<'i>) -> ParseResult<TrackSize<LengthPercentage>> {
    if input
        .try_parse(|i| i.expect_function_matching("minmax"))
        .is_ok()
    {
        return input.parse_nested_block(|i| {
            let min = parse_breadth(i, false)?;
            i.expect_comma()?;
            let max = parse_breadth(i, true)?;
            Ok(TrackSize {
                min,
                max,
                fit_content: None,
            })
        });
    }
    if input
        .try_parse(|i| i.expect_function_matching("fit-content"))
        .is_ok()
    {
        let limit = input.parse_nested_block(|i| LengthPercentage::parse(i, false))?;
        return Ok(TrackSize {
            min: Breadth::Auto,
            max: Breadth::MaxContent,
            fit_content: Some(limit),
        });
    }
    let b = parse_breadth(input, true)?;
    Ok(match b {
        Breadth::Fr(_) => TrackSize {
            min: Breadth::Auto,
            max: b,
            fit_content: None,
        },
        _ => TrackSize {
            min: b,
            max: b,
            fit_content: None,
        },
    })
}

fn parse_line_names<'i>(input: &mut Parser<'i>) -> Vec<String> {
    input
        .try_parse(|i| {
            i.expect_square_bracket_block()?;
            i.parse_nested_block(|i| {
                let mut names = Vec::new();
                while let Ok(name) = i.try_parse(|i| i.expect_ident_cloned()) {
                    names.push(name.to_string());
                }
                Ok::<_, cssparser::ParseError<()>>(names)
            })
        })
        .unwrap_or_default()
}

/// `none | <track-list>` for grid-template-rows/columns.
pub fn parse_track_list<'i>(input: &mut Parser<'i>) -> ParseResult<SpecifiedTrackList> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(TrackList::default());
    }
    let mut list = TrackList {
        tracks: Vec::new(),
        names: Vec::new(),
        auto_repeat: None,
    };
    let mut pending_names = parse_line_names(input);
    loop {
        if input
            .try_parse(|i| i.expect_function_matching("repeat"))
            .is_ok()
        {
            let (count, tracks, names) = input.parse_nested_block(|i| {
                let count = match i.next()?.clone() {
                    Token::Number {
                        int_value: Some(n), ..
                    } if n > 0 => Ok(n as usize),
                    Token::Ident(id) if id.eq_ignore_ascii_case("auto-fill") => Ok(0),
                    Token::Ident(id) if id.eq_ignore_ascii_case("auto-fit") => Ok(usize::MAX),
                    _ => Err(err()),
                }?;
                i.expect_comma()?;
                let mut tracks = Vec::new();
                let mut names = vec![parse_line_names(i)];
                while let Ok(t) = i.try_parse(parse_track_size) {
                    tracks.push(t);
                    names.push(parse_line_names(i));
                }
                if tracks.is_empty() || tracks.len() > MAX_GRID_LINES as usize {
                    return Err(err());
                }
                Ok((count, tracks, names))
            })?;
            match count {
                0 | usize::MAX => {
                    if list.auto_repeat.is_some() {
                        return Err(err());
                    }
                    let kind = if count == 0 {
                        AutoRepeat::Fill
                    } else {
                        AutoRepeat::Fit
                    };
                    list.names.push(std::mem::take(&mut pending_names));
                    list.auto_repeat = Some((kind, list.tracks.len(), tracks));
                    pending_names = Vec::new();
                }
                n => {
                    let room = (MAX_GRID_LINES as usize).saturating_sub(list.tracks.len());
                    for _ in 0..n.min(room / tracks.len()) {
                        for (k, t) in tracks.iter().enumerate() {
                            let mut here = std::mem::take(&mut pending_names);
                            here.extend(names[k].iter().cloned());
                            list.names.push(here);
                            list.tracks.push(*t);
                        }
                        pending_names = names.last().cloned().unwrap_or_default();
                    }
                }
            }
        } else if let Ok(t) = input.try_parse(parse_track_size) {
            if list.tracks.len() < MAX_GRID_LINES as usize {
                list.names.push(std::mem::take(&mut pending_names));
                list.tracks.push(t);
            }
        } else {
            break;
        }
        pending_names.extend(parse_line_names(input));
    }
    list.names.push(pending_names);
    if list.tracks.is_empty() && list.auto_repeat.is_none() {
        return Err(err());
    }
    Ok(list)
}

/// `grid-auto-rows/columns`: one or more track sizes.
pub fn parse_auto_tracks<'i>(
    input: &mut Parser<'i>,
) -> ParseResult<Vec<TrackSize<LengthPercentage>>> {
    let mut tracks = vec![parse_track_size(input)?];
    while let Ok(t) = input.try_parse(parse_track_size) {
        tracks.push(t);
    }
    Ok(tracks)
}

fn compute_breadth(
    b: Breadth<LengthPercentage>,
    cx: &LengthContext,
) -> Breadth<ComputedLengthPercentage> {
    match b {
        Breadth::Length(l) => Breadth::Length(l.compute(cx)),
        Breadth::Fr(f) => Breadth::Fr(f),
        Breadth::Auto => Breadth::Auto,
        Breadth::MinContent => Breadth::MinContent,
        Breadth::MaxContent => Breadth::MaxContent,
    }
}

pub fn compute_track(
    t: &TrackSize<LengthPercentage>,
    cx: &LengthContext,
) -> TrackSize<ComputedLengthPercentage> {
    TrackSize {
        min: compute_breadth(t.min, cx),
        max: compute_breadth(t.max, cx),
        fit_content: t.fit_content.map(|l| l.compute(cx)),
    }
}

pub fn compute_track_list(list: &SpecifiedTrackList, cx: &LengthContext) -> ComputedTrackList {
    TrackList {
        tracks: list.tracks.iter().map(|t| compute_track(t, cx)).collect(),
        names: list.names.clone(),
        auto_repeat: list
            .auto_repeat
            .as_ref()
            .map(|(k, i, t)| (*k, *i, t.iter().map(|t| compute_track(t, cx)).collect())),
    }
}

/// A named area: rows and columns as 0-based half-open line ranges.
#[derive(Clone, Debug, PartialEq)]
pub struct GridArea {
    pub name: String,
    pub rows: (usize, usize),
    pub columns: (usize, usize),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TemplateAreas {
    pub rows: usize,
    pub columns: usize,
    pub areas: Vec<GridArea>,
}

pub fn parse_template_areas<'i>(input: &mut Parser<'i>) -> ParseResult<TemplateAreas> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(TemplateAreas::default());
    }
    let mut grid: Vec<Vec<Option<String>>> = Vec::new();
    while let Ok(row) = input.try_parse(|i| i.expect_string().map(|s| s.to_string())) {
        let cells: Vec<Option<String>> = row
            .split_ascii_whitespace()
            .map(|c| {
                if c.chars().all(|ch| ch == '.') {
                    None
                } else {
                    Some(c.to_owned())
                }
            })
            .collect();
        if grid.first().is_some_and(|first| first.len() != cells.len()) || cells.is_empty() {
            return Err(err());
        }
        grid.push(cells);
    }
    if grid.is_empty() {
        return Err(err());
    }
    let mut areas: Vec<GridArea> = Vec::new();
    for (r, row) in grid.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            let Some(name) = cell else { continue };
            match areas.iter_mut().find(|a| &a.name == name) {
                Some(a) => {
                    a.rows.0 = a.rows.0.min(r);
                    a.rows.1 = a.rows.1.max(r + 1);
                    a.columns.0 = a.columns.0.min(c);
                    a.columns.1 = a.columns.1.max(c + 1);
                }
                None => areas.push(GridArea {
                    name: name.clone(),
                    rows: (r, r + 1),
                    columns: (c, c + 1),
                }),
            }
        }
    }
    // Areas must be rectangles.
    for a in &areas {
        let rectangle = grid[a.rows.0..a.rows.1].iter().all(|row| {
            row[a.columns.0..a.columns.1]
                .iter()
                .all(|cell| cell.as_deref() == Some(a.name.as_str()))
        });
        if !rectangle {
            return Err(err());
        }
    }
    Ok(TemplateAreas {
        rows: grid.len(),
        columns: grid[0].len(),
        areas,
    })
}

/// Line numbers and spans are clamped to this many lines, and track lists keep
/// at most this many tracks (as Firefox does), so values such as
/// `span 2000000000` cannot make layout allocate for billions of tracks.
pub const MAX_GRID_LINES: i32 = 10_000;

/// `grid-row-start` and friends.
#[derive(Clone, Debug, PartialEq)]
pub enum GridLine {
    Auto,
    /// Line number (negative counts from the end) and optional name.
    Line(i32, Option<String>),
    Span(u32, Option<String>),
    /// A bare name: an area name or a line name.
    Ident(String),
}

pub fn parse_grid_line<'i>(input: &mut Parser<'i>) -> ParseResult<GridLine> {
    if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
        return Ok(GridLine::Auto);
    }
    let span = input.try_parse(|i| i.expect_ident_matching("span")).is_ok();
    let mut number = None;
    let mut name = None;
    for _ in 0..2 {
        if number.is_none()
            && let Ok(n) = input.try_parse(|i| i.expect_integer())
        {
            if n == 0 || (span && n < 0) {
                return Err(err());
            }
            number = Some(n);
            continue;
        }
        if name.is_none()
            && let Ok(id) = input.try_parse(|i| i.expect_ident_cloned())
        {
            if id.eq_ignore_ascii_case("span") || id.eq_ignore_ascii_case("auto") {
                return Err(err());
            }
            name = Some(id.to_string());
            continue;
        }
        break;
    }
    let span = span || input.try_parse(|i| i.expect_ident_matching("span")).is_ok();
    Ok(match (span, number, name) {
        (true, n, name) if n.is_some() || name.is_some() => {
            GridLine::Span(n.unwrap_or(1).min(MAX_GRID_LINES) as u32, name)
        }
        (false, Some(n), name) => GridLine::Line(n.clamp(-MAX_GRID_LINES, MAX_GRID_LINES), name),
        (false, None, Some(name)) => GridLine::Ident(name),
        _ => return Err(err()),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoFlow {
    pub column: bool,
    pub dense: bool,
}

pub fn parse_auto_flow<'i>(input: &mut Parser<'i>) -> ParseResult<AutoFlow> {
    let mut flow = AutoFlow {
        column: false,
        dense: false,
    };
    let mut any = false;
    for _ in 0..2 {
        let Ok(id) = input.try_parse(|i| i.expect_ident_cloned()) else {
            break;
        };
        match_ignore_ascii_case! { &id,
            "row" => {},
            "column" => flow.column = true,
            "dense" => flow.dense = true,
            _ => return Err(err()),
        }
        any = true;
    }
    if any { Ok(flow) } else { Err(err()) }
}

/// Shared computed template data (rows, columns, areas).
pub type SharedTracks = Arc<ComputedTrackList>;

#[cfg(test)]
mod tests {
    use super::*;

    fn tracks(css: &str) -> SpecifiedTrackList {
        let mut p = Parser::new(css);
        let t = parse_track_list(&mut p).unwrap();
        p.expect_exhausted().unwrap();
        t
    }

    #[test]
    fn track_lists() {
        let t = tracks(
            "[a] 100px [b c] 1fr minmax(10%, max-content) repeat(2, [r] 2fr auto) fit-content(50px) [end]",
        );
        assert_eq!(t.tracks.len(), 8);
        assert_eq!(t.names[0], ["a"]);
        assert_eq!(t.names[1], ["b", "c"]);
        assert_eq!(t.names[3], ["r"]);
        assert_eq!(t.names[8], ["end"]);
        assert_eq!(t.tracks[1].max, Breadth::Fr(1.0));
        assert_eq!(t.tracks[1].min, Breadth::Auto);
        assert!(t.tracks[7].fit_content.is_some());
        let t = tracks("repeat(auto-fill, minmax(200px, 1fr))");
        assert!(matches!(t.auto_repeat, Some((AutoRepeat::Fill, 0, ref r)) if r.len() == 1));
        let mut p = Parser::new("1fr repeat(auto-fit, 10px) repeat(auto-fill, 10px)");
        assert!(parse_track_list(&mut p).is_err() || !p.is_exhausted());
    }

    #[test]
    fn areas_and_lines() {
        let mut p = Parser::new("\"head head\" \"nav main\" \". main\"");
        let a = parse_template_areas(&mut p).unwrap();
        assert_eq!((a.rows, a.columns), (3, 2));
        let main = a.areas.iter().find(|a| a.name == "main").unwrap();
        assert_eq!((main.rows, main.columns), ((1, 3), (1, 2)));
        let mut p = Parser::new("\"a b\" \"b a\"");
        assert!(parse_template_areas(&mut p).is_err(), "non-rectangular");
        let line = |css: &str| parse_grid_line(&mut Parser::new(css)).ok();
        assert_eq!(line("span 2"), Some(GridLine::Span(2, None)));
        assert_eq!(line("-1"), Some(GridLine::Line(-1, None)));
        assert_eq!(line("main"), Some(GridLine::Ident("main".into())));
        assert_eq!(line("2 col"), Some(GridLine::Line(2, Some("col".into()))));
        assert_eq!(line("0"), None);
    }

    #[test]
    fn huge_line_numbers_spans_and_repeats_are_clamped() {
        let line = |css: &str| parse_grid_line(&mut Parser::new(css)).ok();
        assert_eq!(line("span 2000000000"), Some(GridLine::Span(10_000, None)));
        assert_eq!(
            line("2000000000 a"),
            Some(GridLine::Line(10_000, Some("a".into())))
        );
        assert_eq!(line("-2000000000"), Some(GridLine::Line(-10_000, None)));
        let t = tracks("repeat(2000000000, 1px 2px) repeat(9999, 3px) 4px");
        assert_eq!(t.tracks.len(), MAX_GRID_LINES as usize);
        assert_eq!(t.names.len(), t.tracks.len() + 1);
        let css = format!("repeat(3, {})", "1px ".repeat(20_000));
        assert!(parse_track_list(&mut Parser::new(&css)).is_err());
    }
}
