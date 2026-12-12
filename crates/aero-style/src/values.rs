//! Specified value types and their parsers.
use cssparser::{Parser, Token, match_ignore_ascii_case};

pub type ParseResult<T> = Result<T, cssparser::ParseError<()>>;

pub(crate) fn err() -> cssparser::ParseError<()> {
    cssparser::ParseError::custom(())
}

pub(crate) fn invalid<T>(_input: &Parser<'_>) -> ParseResult<T> {
    Err(err())
}

/// An sRGB color with 8-bit channels; alpha is 0–255.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const TRANSPARENT: Rgba = Rgba::new(0, 0, 0, 0);
    pub const BLACK: Rgba = Rgba::new(0, 0, 0, 255);
    pub const WHITE: Rgba = Rgba::new(255, 255, 255, 255);

    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
    pub fn to_array(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }
    fn from_unit(r: f32, g: f32, b: f32, alpha: f32) -> Self {
        let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        Self::new(c(r), c(g), c(b), c(alpha))
    }
}

impl std::fmt::Display for Rgba {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.a == 255 {
            write!(f, "rgb({}, {}, {})", self.r, self.g, self.b)
        } else {
            let a = (self.a as f32 / 255.0 * 1000.0).round() / 1000.0;
            write!(f, "rgba({}, {}, {}, {a})", self.r, self.g, self.b)
        }
    }
}

/// A specified color; `currentcolor` is resolved against the element's `color`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Color {
    CurrentColor,
    Rgba(Rgba),
}

impl Color {
    pub fn parse<'i>(input: &mut Parser<'i>) -> ParseResult<Self> {
        use cssparser_color::Color as C;
        // `light-dark(light, dark)`: Aero renders with a light color scheme.
        if let Ok(light) = input.try_parse(|i| {
            i.expect_function_matching("light-dark")?;
            i.parse_nested_block(|i| {
                let light = Color::parse(i)?;
                i.expect_comma()?;
                Color::parse(i)?;
                Ok(light)
            })
        }) {
            return Ok(light);
        }
        let parsed = cssparser_color::Color::parse(input)?;
        let o = |v: Option<f32>| v.unwrap_or(0.0);
        let alpha = |v: Option<f32>| v.unwrap_or(1.0);
        Ok(match parsed {
            C::CurrentColor => Color::CurrentColor,
            C::Rgba(c) => Color::Rgba(Rgba::new(
                c.red,
                c.green,
                c.blue,
                (c.alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
            )),
            C::Hsl(c) => {
                let (r, g, b) = cssparser_color::hsl_to_rgb(
                    o(c.hue).rem_euclid(360.0) / 360.0,
                    o(c.saturation).clamp(0.0, 1.0),
                    o(c.lightness).clamp(0.0, 1.0),
                );
                Color::Rgba(Rgba::from_unit(r, g, b, alpha(c.alpha)))
            }
            C::Hwb(c) => {
                let (r, g, b) = cssparser_color::hwb_to_rgb(
                    o(c.hue).rem_euclid(360.0) / 360.0,
                    o(c.whiteness).clamp(0.0, 1.0),
                    o(c.blackness).clamp(0.0, 1.0),
                );
                Color::Rgba(Rgba::from_unit(r, g, b, alpha(c.alpha)))
            }
            C::Lab(c) => Color::Rgba(lab_to_srgb(o(c.lightness), o(c.a), o(c.b), alpha(c.alpha))),
            C::Lch(c) => {
                let (a, b) = polar(o(c.chroma), o(c.hue));
                Color::Rgba(lab_to_srgb(o(c.lightness), a, b, alpha(c.alpha)))
            }
            C::Oklab(c) => Color::Rgba(oklab_to_srgb(
                o(c.lightness),
                o(c.a),
                o(c.b),
                alpha(c.alpha),
            )),
            C::Oklch(c) => {
                let (a, b) = polar(o(c.chroma), o(c.hue));
                Color::Rgba(oklab_to_srgb(o(c.lightness), a, b, alpha(c.alpha)))
            }
            C::ColorFunction(c) => {
                use cssparser::color::PredefinedColorSpace as S;
                let (r, g, b) = (o(c.c1), o(c.c2), o(c.c3));
                let rgb = match c.color_space {
                    S::Srgb => (r, g, b),
                    S::SrgbLinear => (gamma(r), gamma(g), gamma(b)),
                    // Other spaces are approximated as sRGB until wide-gamut output exists.
                    _ => (r, g, b),
                };
                Color::Rgba(Rgba::from_unit(rgb.0, rgb.1, rgb.2, alpha(c.alpha)))
            }
        })
    }

    pub fn resolve(self, current: Rgba) -> Rgba {
        match self {
            Color::CurrentColor => current,
            Color::Rgba(c) => c,
        }
    }
}

fn polar(chroma: f32, hue: f32) -> (f32, f32) {
    let h = hue.to_radians();
    (chroma * h.cos(), chroma * h.sin())
}

fn gamma(v: f32) -> f32 {
    if v.abs() <= 0.0031308 {
        12.92 * v
    } else {
        v.signum() * (1.055 * v.abs().powf(1.0 / 2.4) - 0.055)
    }
}

fn linear_srgb(r: f32, g: f32, b: f32, alpha: f32) -> Rgba {
    Rgba::from_unit(gamma(r), gamma(g), gamma(b), alpha)
}

fn oklab_to_srgb(l: f32, a: f32, b: f32, alpha: f32) -> Rgba {
    let l_ = l + 0.396_337_78 * a + 0.215_803_76 * b;
    let m_ = l - 0.105_561_346 * a - 0.063_854_17 * b;
    let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;
    let (l3, m3, s3) = (l_.powi(3), m_.powi(3), s_.powi(3));
    linear_srgb(
        4.076_741_7 * l3 - 3.307_711_6 * m3 + 0.230_969_94 * s3,
        -1.268_438 * l3 + 2.609_757_4 * m3 - 0.341_319_38 * s3,
        -0.004_196_086_3 * l3 - 0.703_418_6 * m3 + 1.707_614_7 * s3,
        alpha,
    )
}

fn lab_to_srgb(l: f32, a: f32, b: f32, alpha: f32) -> Rgba {
    // CIE Lab (D50) -> XYZ (D50) -> Bradford to D65 -> linear sRGB.
    let (k, e) = (24389.0 / 27.0, 216.0 / 24389.0);
    let fy = (l + 16.0) / 116.0;
    let fx = a / 500.0 + fy;
    let fz = fy - b / 200.0;
    let x = if fx.powi(3) > e {
        fx.powi(3)
    } else {
        (116.0 * fx - 16.0) / k
    };
    let y = if l > k * e { fy.powi(3) } else { l / k };
    let z = if fz.powi(3) > e {
        fz.powi(3)
    } else {
        (116.0 * fz - 16.0) / k
    };
    let (x, y, z) = (x * 0.964_22, y, z * 0.825_21);
    let (x, y, z) = (
        0.955_576_6 * x - 0.023_039_3 * y + 0.063_163_6 * z,
        -0.028_289_5 * x + 1.009_941_6 * y + 0.021_007_7 * z,
        0.012_298_2 * x - 0.020_483 * y + 1.329_909_8 * z,
    );
    linear_srgb(
        3.240_97 * x - 1.537_383_2 * y - 0.498_610_76 * z,
        -0.969_243_6 * x + 1.875_967_5 * y + 0.041_555_06 * z,
        0.055_630_08 * x - 0.203_976_96 * y + 1.056_971_5 * z,
        alpha,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LengthUnit {
    Px,
    Em,
    Rem,
    Ex,
    Ch,
    Vw,
    Vh,
    Vmin,
    Vmax,
    Pt,
    Pc,
    In,
    Cm,
    Mm,
    Q,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Length {
    pub value: f32,
    pub unit: LengthUnit,
}

/// What relative lengths resolve against while computing values.
#[derive(Clone, Copy, Debug)]
pub struct LengthContext {
    pub font_size: f32,
    pub root_font_size: f32,
    pub viewport_width: f32,
    pub viewport_height: f32,
}

std::thread_local! {
    static USED_VIEWPORT_UNITS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn reset_viewport_units_used() {
    USED_VIEWPORT_UNITS.set(false);
}

pub(crate) fn take_viewport_units_used() -> bool {
    USED_VIEWPORT_UNITS.replace(false)
}

impl Length {
    /// Unit spelling for specified-value CSSOM serialization.
    pub fn unit_name(self) -> &'static str {
        match self.unit {
            LengthUnit::Px => "px",
            LengthUnit::Em => "em",
            LengthUnit::Rem => "rem",
            LengthUnit::Ex => "ex",
            LengthUnit::Ch => "ch",
            LengthUnit::Vw => "vw",
            LengthUnit::Vh => "vh",
            LengthUnit::Vmin => "vmin",
            LengthUnit::Vmax => "vmax",
            LengthUnit::Pt => "pt",
            LengthUnit::Pc => "pc",
            LengthUnit::In => "in",
            LengthUnit::Cm => "cm",
            LengthUnit::Mm => "mm",
            LengthUnit::Q => "q",
        }
    }
    pub const ZERO: Length = Length::px(0.0);
    pub const fn px(value: f32) -> Self {
        Self {
            value,
            unit: LengthUnit::Px,
        }
    }

    pub(crate) fn from_dimension(value: f32, unit: &str) -> Option<Self> {
        use LengthUnit::*;
        // Aero's viewport never changes size, so small/large/dynamic viewport units
        // equal the plain ones; container query units fall back to the small viewport
        // (CSS Containment 3 §6.1) since container queries are not supported.
        // `lh`/`rlh` assume `line-height: normal` (1.2) and `cap`/`ic`/`rex`/`rch`/`ric`
        // use conventional font-metric approximations.
        let (unit, scale) = match_ignore_ascii_case! { unit,
            "px" => (Px, 1.0), "em" => (Em, 1.0), "rem" => (Rem, 1.0), "ex" => (Ex, 1.0), "ch" => (Ch, 1.0),
            "vw" | "svw" | "lvw" | "dvw" | "vi" | "svi" | "lvi" | "dvi" | "cqw" | "cqi" => (Vw, 1.0),
            "vh" | "svh" | "lvh" | "dvh" | "vb" | "svb" | "lvb" | "dvb" | "cqh" | "cqb" => (Vh, 1.0),
            "vmin" | "svmin" | "lvmin" | "dvmin" | "cqmin" => (Vmin, 1.0),
            "vmax" | "svmax" | "lvmax" | "dvmax" | "cqmax" => (Vmax, 1.0),
            "lh" => (Em, 1.2), "rlh" => (Rem, 1.2), "cap" => (Em, 0.7), "ic" => (Em, 1.0),
            "rex" | "rch" => (Rem, 0.5), "ric" => (Rem, 1.0),
            "pt" => (Pt, 1.0), "pc" => (Pc, 1.0), "in" => (In, 1.0), "cm" => (Cm, 1.0), "mm" => (Mm, 1.0), "q" => (Q, 1.0),
            _ => return None,
        };
        Some(Self {
            value: value * scale,
            unit,
        })
    }

    pub fn to_px(self, cx: &LengthContext) -> f32 {
        use LengthUnit::*;
        let v = self.value;
        finite_px(match self.unit {
            Px => v,
            Em => v * cx.font_size,
            Rem => v * cx.root_font_size,
            // Font metrics are not available here; use the conventional approximations.
            Ex => v * cx.font_size * 0.5,
            Ch => v * cx.font_size * 0.5,
            Vw => {
                USED_VIEWPORT_UNITS.set(true);
                v * cx.viewport_width / 100.0
            }
            Vh => {
                USED_VIEWPORT_UNITS.set(true);
                v * cx.viewport_height / 100.0
            }
            Vmin => {
                USED_VIEWPORT_UNITS.set(true);
                v * cx.viewport_width.min(cx.viewport_height) / 100.0
            }
            Vmax => {
                USED_VIEWPORT_UNITS.set(true);
                v * cx.viewport_width.max(cx.viewport_height) / 100.0
            }
            Pt => v * 96.0 / 72.0,
            Pc => v * 16.0,
            In => v * 96.0,
            Cm => v * 96.0 / 2.54,
            Mm => v * 96.0 / 25.4,
            Q => v * 96.0 / 101.6,
        })
    }
}

/// Largest magnitude of a computed length in px: about Chrome's layout range
/// (2^25 px). Larger lengths (`1e39px` is infinite in f32) clamp to it, so layout
/// only ever sees finite values.
pub const MAX_PX: f32 = 33_554_428.0;

/// `v` clamped to ±[`MAX_PX`]; NaN (`calc(1e39px - 1e39px)`) becomes 0.
pub fn finite_px(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(-MAX_PX, MAX_PX)
    }
}

/// Unitless numbers (`flex-grow`, `line-height: 2`, transform factors) clamp to the same finite range.
pub fn finite_number(v: f32) -> f32 {
    finite_px(v)
}

/// Parses a `<length>`; unitless zero is accepted.
pub fn parse_length<'i>(input: &mut Parser<'i>, allow_negative: bool) -> ParseResult<Length> {
    let length = match *input.next()? {
        Token::Dimension {
            value, ref unit, ..
        } => Length::from_dimension(value, unit),
        Token::Number { value: 0.0, .. } => Some(Length::ZERO),
        _ => None,
    };
    match length {
        Some(l) if allow_negative || l.value >= 0.0 => Ok(l),
        _ => Err(crate::values::err()),
    }
}

/// A length or a percentage (stored as a fraction of 100).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LengthPercentage {
    Length(Length),
    Percent(f32),
    /// `calc()`, `min()`, `max()` or `clamp()`.
    Calc(SpecifiedCalc),
}

impl LengthPercentage {
    pub fn parse<'i>(input: &mut Parser<'i>, allow_negative: bool) -> ParseResult<Self> {
        if let Ok(calc) = input.try_parse(SpecifiedCalc::parse) {
            // Range checks happen at use time for calc (values are clamped, not rejected).
            return Ok(Self::Calc(calc));
        }
        if let Ok(p) = input.try_parse(|i| i.expect_percentage()) {
            if !allow_negative && p < 0.0 {
                return invalid(input);
            }
            return Ok(Self::Percent(p * 100.0));
        }
        parse_length(input, allow_negative).map(Self::Length)
    }
    pub fn compute(self, cx: &LengthContext) -> ComputedLengthPercentage {
        match self {
            Self::Length(l) => ComputedLengthPercentage::Px(l.to_px(cx)),
            Self::Percent(p) => ComputedLengthPercentage::Percent(finite_px(p)),
            Self::Calc(c) => c.compute(cx),
        }
    }
}

const UNITS: [LengthUnit; 15] = [
    LengthUnit::Px,
    LengthUnit::Em,
    LengthUnit::Rem,
    LengthUnit::Ex,
    LengthUnit::Ch,
    LengthUnit::Vw,
    LengthUnit::Vh,
    LengthUnit::Vmin,
    LengthUnit::Vmax,
    LengthUnit::Pt,
    LengthUnit::Pc,
    LengthUnit::In,
    LengthUnit::Cm,
    LengthUnit::Mm,
    LengthUnit::Q,
];
const PERCENT: usize = 15;

impl std::fmt::Display for Length {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", self.value, self.unit_name())
    }
}
impl std::fmt::Display for LengthPercentage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Length(l) => write!(f, "{l}"),
            Self::Percent(p) => write!(f, "{p}%"),
            Self::Calc(c) => write!(f, "{c}"),
        }
    }
}
/// A linear combination of units and percent: Σ coefficient × unit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpecifiedLinear([f32; 16]);

impl SpecifiedLinear {
    fn zero() -> Self {
        Self([0.0; 16])
    }
    fn unit(index: usize, value: f32) -> Self {
        let mut c = Self::zero();
        c.0[index] = value;
        c
    }
    fn scale(mut self, k: f32) -> Self {
        for v in &mut self.0 {
            *v *= k;
        }
        self
    }
    fn add(mut self, o: Self, sign: f32) -> Self {
        for (a, b) in self.0.iter_mut().zip(o.0) {
            *a += sign * b;
        }
        self
    }
    fn compute(&self, cx: &LengthContext) -> Linear {
        let px = UNITS
            .iter()
            .zip(self.0)
            .filter(|(_, k)| *k != 0.0)
            .map(|(u, k)| Length { value: k, unit: *u }.to_px(cx))
            .sum::<f32>();
        Linear {
            px: finite_px(px),
            percent: finite_px(self.0[PERCENT]),
        }
    }
}

/// `clamp(min, value, max)`; `calc(x)` is clamp(-∞, x, +∞), `min(a, b)` is clamp(-∞, a, b),
/// `max(a, b)` is clamp(b, a, +∞).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpecifiedCalc {
    min: Option<SpecifiedLinear>,
    value: SpecifiedLinear,
    max: Option<SpecifiedLinear>,
}

impl std::fmt::Display for SpecifiedLinear {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut first = true;
        for (index, value) in self
            .0
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, value)| *value != 0.)
        {
            if !first {
                f.write_str(if value < 0. { " - " } else { " + " })?;
            }
            let magnitude = if first { value } else { value.abs() };
            if index == PERCENT {
                write!(f, "{magnitude}%")?;
            } else {
                write!(
                    f,
                    "{}",
                    Length {
                        value: magnitude,
                        unit: UNITS[index]
                    }
                )?;
            }
            first = false;
        }
        if first {
            f.write_str("0px")?;
        }
        Ok(())
    }
}
impl std::fmt::Display for SpecifiedCalc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.min, &self.max) {
            (None, None) => write!(f, "calc({})", self.value),
            (Some(min), None) => write!(f, "max(calc({min}), calc({}))", self.value),
            (None, Some(max)) => write!(f, "min(calc({}), calc({max}))", self.value),
            (Some(min), Some(max)) => {
                write!(f, "clamp(calc({min}), calc({}), calc({max}))", self.value)
            }
        }
    }
}
/// Intermediate calc operand: a plain number, a length-percentage
/// combination, or a nested `min()`/`max()`/`clamp()` (which sums and
/// products keep bounded by distributing over its bounds).
#[derive(Clone, Copy)]
enum Operand {
    Number(f32),
    Linear(SpecifiedLinear),
    Bounded(SpecifiedCalc),
}

impl SpecifiedCalc {
    /// `calc(<percent>% - <length>)`, used for edge offsets in positions.
    pub fn from_percent_minus(percent: f32, length: Length) -> Self {
        let index = UNITS
            .iter()
            .position(|u| *u == length.unit)
            .expect("known unit");
        let value = SpecifiedLinear::unit(PERCENT, percent)
            .add(SpecifiedLinear::unit(index, length.value), -1.0);
        Self {
            min: None,
            value,
            max: None,
        }
    }

    pub fn parse<'i>(input: &mut Parser<'i>) -> ParseResult<Self> {
        let name = input.expect_function()?.clone();
        input.parse_nested_block(|i| Self::parse_function(&name, i))
    }

    /// The math function `name` whose arguments `i` holds.
    fn parse_function<'i>(name: &str, i: &mut Parser<'i>) -> ParseResult<Self> {
        {
            let linear = |i: &mut Parser<'i>| match parse_sum(i)? {
                Operand::Linear(l) => Ok(l),
                // A bare zero is not a length inside calc; reject numbers.
                Operand::Number(_) | Operand::Bounded(_) => Err(err()),
            };
            match_ignore_ascii_case! { name,
                "calc" | "-webkit-calc" => match parse_sum(i)? {
                    Operand::Linear(value) => Ok(Self { min: None, value, max: None }),
                    Operand::Bounded(calc) => Ok(calc),
                    Operand::Number(_) => Err(err()),
                },
                "min" => {
                    let a = linear(i)?;
                    i.expect_comma()?;
                    let b = linear(i)?;
                    Ok(Self { min: None, value: a, max: Some(b) })
                },
                "max" => {
                    let a = linear(i)?;
                    i.expect_comma()?;
                    let b = linear(i)?;
                    Ok(Self { min: Some(b), value: a, max: None })
                },
                "clamp" => {
                    let lo = linear(i)?;
                    i.expect_comma()?;
                    let v = linear(i)?;
                    i.expect_comma()?;
                    let hi = linear(i)?;
                    Ok(Self { min: Some(lo), value: v, max: Some(hi) })
                },
                _ => Err(err()),
            }
        }
    }

    /// `self + sign × linear`: the shift applies to the value and both bounds.
    fn shift(self, linear: SpecifiedLinear, sign: f32) -> Self {
        Self {
            min: self.min.map(|l| l.add(linear, sign)),
            value: self.value.add(linear, sign),
            max: self.max.map(|l| l.add(linear, sign)),
        }
    }

    /// `self × k`; a negative factor swaps the bounds.
    fn scale(self, k: f32) -> Self {
        let (min, max) = if k < 0. {
            (self.max, self.min)
        } else {
            (self.min, self.max)
        };
        Self {
            min: min.map(|l| l.scale(k)),
            value: self.value.scale(k),
            max: max.map(|l| l.scale(k)),
        }
    }

    pub fn compute(&self, cx: &LengthContext) -> ComputedLengthPercentage {
        let calc = ComputedCalc {
            min: self.min.map(|l| l.compute(cx)),
            value: self.value.compute(cx),
            max: self.max.map(|l| l.compute(cx)),
        };
        let has_percent = [calc.min, Some(calc.value), calc.max]
            .iter()
            .flatten()
            .any(|l| l.percent != 0.0);
        if has_percent {
            if calc.min.is_none() && calc.max.is_none() && calc.value.px == 0.0 {
                ComputedLengthPercentage::Percent(calc.value.percent)
            } else {
                ComputedLengthPercentage::Calc(calc.into())
            }
        } else {
            ComputedLengthPercentage::Px(calc.resolve(0.0))
        }
    }
}

fn parse_sum<'i>(input: &mut Parser<'i>) -> ParseResult<Operand> {
    let mut acc = parse_product(input)?;
    while let Ok(sign) = input.try_parse(|i| match i.next()? {
        Token::Delim('+') => Ok(1.0),
        Token::Delim('-') => Ok(-1.0),
        _ => Err(err()),
    }) {
        let rhs = parse_product(input)?;
        acc = match (acc, rhs) {
            (Operand::Number(a), Operand::Number(b)) => Operand::Number(a + sign * b),
            (Operand::Linear(a), Operand::Linear(b)) => Operand::Linear(a.add(b, sign)),
            (Operand::Bounded(a), Operand::Linear(b)) => Operand::Bounded(a.shift(b, sign)),
            (Operand::Linear(a), Operand::Bounded(b)) => {
                Operand::Bounded(b.scale(sign).shift(a, 1.))
            }
            _ => return Err(err()),
        };
    }
    Ok(acc)
}

fn parse_product<'i>(input: &mut Parser<'i>) -> ParseResult<Operand> {
    let mut acc = parse_operand(input)?;
    while let Ok(divide) = input.try_parse(|i| match i.next()? {
        Token::Delim('*') => Ok(false),
        Token::Delim('/') => Ok(true),
        _ => Err(err()),
    }) {
        let rhs = parse_operand(input)?;
        acc = match (acc, rhs, divide) {
            (Operand::Number(a), Operand::Number(b), false) => Operand::Number(a * b),
            (Operand::Number(a), Operand::Number(b), true) if b != 0.0 => Operand::Number(a / b),
            (Operand::Linear(l), Operand::Number(k), false)
            | (Operand::Number(k), Operand::Linear(l), false) => Operand::Linear(l.scale(k)),
            (Operand::Linear(l), Operand::Number(k), true) if k != 0.0 => {
                Operand::Linear(l.scale(1.0 / k))
            }
            (Operand::Bounded(c), Operand::Number(k), false)
            | (Operand::Number(k), Operand::Bounded(c), false) => Operand::Bounded(c.scale(k)),
            (Operand::Bounded(c), Operand::Number(k), true) if k != 0.0 => {
                Operand::Bounded(c.scale(1.0 / k))
            }
            _ => return Err(err()),
        };
    }
    Ok(acc)
}

fn parse_operand<'i>(input: &mut Parser<'i>) -> ParseResult<Operand> {
    match input.next()?.clone() {
        Token::Number { value, .. } => Ok(Operand::Number(value)),
        Token::Percentage { unit_value, .. } => Ok(Operand::Linear(SpecifiedLinear::unit(
            PERCENT,
            unit_value * 100.0,
        ))),
        Token::Dimension { value, unit, .. } => {
            let length = Length::from_dimension(value, &unit).ok_or_else(err)?;
            let index = UNITS
                .iter()
                .position(|u| *u == length.unit)
                .expect("known unit");
            Ok(Operand::Linear(SpecifiedLinear::unit(index, value)))
        }
        Token::ParenthesisBlock => input.parse_nested_block(parse_sum),
        Token::Function(name) if name.eq_ignore_ascii_case("calc") => {
            input.parse_nested_block(parse_sum)
        }
        Token::Function(name)
            if ["min", "max", "clamp"]
                .iter()
                .any(|f| name.eq_ignore_ascii_case(f)) =>
        {
            let calc = input.parse_nested_block(|i| SpecifiedCalc::parse_function(&name, i))?;
            Ok(match (calc.min, calc.max) {
                (None, None) => Operand::Linear(calc.value),
                _ => Operand::Bounded(calc),
            })
        }
        _ => Err(err()),
    }
}

/// `px + percent% of the basis`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Linear {
    pub px: f32,
    pub percent: f32,
}

impl Linear {
    fn resolve(self, basis: f32) -> f32 {
        self.px + basis * self.percent / 100.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ComputedCalc {
    pub min: Option<Linear>,
    pub value: Linear,
    pub max: Option<Linear>,
}

impl ComputedCalc {
    pub fn resolve(self, basis: f32) -> f32 {
        let mut v = self.value.resolve(basis);
        if let Some(max) = self.max {
            v = v.min(max.resolve(basis));
        }
        if let Some(min) = self.min {
            v = v.max(min.resolve(basis));
        }
        finite_px(v)
    }
}

/// An interned [`ComputedCalc`]: a shared reference, so lengths stay `Copy` at
/// 16 bytes instead of carrying the whole expression (every computed style has
/// some forty of them). Equal expressions share one allocation, so the table
/// holds each distinct expression a document's styles produce once; it is
/// never freed, which bounds it by the distinct values seen, not by use.
#[derive(Clone, Copy)]
pub struct CalcRef(&'static ComputedCalc);

impl CalcRef {
    pub fn new(calc: ComputedCalc) -> Self {
        type Key = [u32; 8];
        fn key(c: &ComputedCalc) -> Key {
            let lin = |l: Option<Linear>| {
                l.map_or([u32::MAX, 0, 0], |l| {
                    [0, l.px.to_bits(), l.percent.to_bits()]
                })
            };
            let (min, max) = (lin(c.min), lin(c.max));
            [
                min[0],
                min[1],
                min[2],
                c.value.px.to_bits(),
                c.value.percent.to_bits(),
                max[0],
                max[1],
                max[2],
            ]
        }
        thread_local! {
            static RECENT: std::cell::RefCell<crate::FxHashMap<Key, CalcRef>> = Default::default();
        }
        static TABLE: std::sync::OnceLock<std::sync::Mutex<crate::FxHashMap<Key, CalcRef>>> =
            std::sync::OnceLock::new();
        let key = key(&calc);
        if let Some(found) = RECENT.with(|r| r.borrow().get(&key).copied()) {
            return found;
        }
        let table = TABLE.get_or_init(Default::default);
        let found = match table.lock() {
            Ok(mut table) => *table
                .entry(key)
                .or_insert_with(|| CalcRef(Box::leak(Box::new(calc)))),
            Err(_) => CalcRef(Box::leak(Box::new(calc))),
        };
        RECENT.with(|r| r.borrow_mut().insert(key, found));
        found
    }
}

impl From<ComputedCalc> for CalcRef {
    fn from(calc: ComputedCalc) -> Self {
        Self::new(calc)
    }
}

impl std::ops::Deref for CalcRef {
    type Target = ComputedCalc;
    fn deref(&self) -> &ComputedCalc {
        self.0
    }
}

impl PartialEq for CalcRef {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0) || *self.0 == *other.0
    }
}

impl std::fmt::Debug for CalcRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Lengths are absolute after computation; percentages resolve during layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ComputedLengthPercentage {
    Px(f32),
    Percent(f32),
    /// A calc expression that involves percentages.
    Calc(CalcRef),
}

impl ComputedLengthPercentage {
    pub fn resolve(self, basis: f32) -> f32 {
        match self {
            Self::Px(v) => v,
            Self::Percent(p) => finite_px(basis * p / 100.0),
            Self::Calc(c) => c.resolve(basis),
        }
    }
    /// The value when no percentage basis is known (percentages count as zero).
    pub fn has_percentage(self) -> bool {
        !matches!(self, Self::Px(_))
    }
}

impl std::fmt::Display for ComputedLengthPercentage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Px(v) => write!(f, "{}px", fmt_num(*v)),
            Self::Percent(p) => write!(f, "{}%", fmt_num(*p)),
            Self::Calc(c) => {
                let lin = |l: Linear| format!("{}px + {}%", fmt_num(l.px), fmt_num(l.percent));
                write!(
                    f,
                    "clamp({}, {}, {})",
                    c.min.map_or("-inf".into(), lin),
                    lin(c.value),
                    c.max.map_or("inf".into(), lin)
                )
            }
        }
    }
}

/// Intrinsic sizing keywords for `width`/`height` and their min/max (CSS Sizing 3 §3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntrinsicSize {
    MinContent,
    MaxContent,
    FitContent,
}

impl IntrinsicSize {
    /// The keyword, including legacy prefixed spellings.
    pub fn parse<'i>(input: &mut Parser<'i>) -> ParseResult<Self> {
        let ident = input.expect_ident()?.clone();
        Ok(match_ignore_ascii_case! { &ident,
            "min-content" | "-webkit-min-content" | "-moz-min-content" => Self::MinContent,
            "max-content" | "-webkit-max-content" | "-moz-max-content" => Self::MaxContent,
            "fit-content" | "-webkit-fit-content" | "-moz-fit-content" => Self::FitContent,
            _ => return Err(crate::values::err()),
        })
    }
}

/// `auto | <length-percentage>`, also used for `none` in max-* properties.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LengthPercentageAuto {
    /// Sizing properties only.
    Intrinsic(IntrinsicSize),
    Auto,
    LengthPercentage(LengthPercentage),
}

impl LengthPercentageAuto {
    pub fn parse<'i>(
        input: &mut Parser<'i>,
        allow_negative: bool,
        keyword: &str,
    ) -> ParseResult<Self> {
        if input
            .try_parse(|i| i.expect_ident_matching(keyword))
            .is_ok()
        {
            return Ok(Self::Auto);
        }
        LengthPercentage::parse(input, allow_negative).map(Self::LengthPercentage)
    }
    /// A size property's value: `keyword`, an intrinsic sizing keyword, or a
    /// length-percentage. `stretch` and its prefixed forms act as `auto`.
    pub fn parse_size<'i>(input: &mut Parser<'i>, keyword: &str) -> ParseResult<Self> {
        if let Ok(k) = input.try_parse(IntrinsicSize::parse) {
            return Ok(Self::Intrinsic(k));
        }
        if input
            .try_parse(|i| {
                let ident = i.expect_ident()?.clone();
                match_ignore_ascii_case! { &ident,
                    "stretch" | "-webkit-fill-available" | "-moz-available" => Ok(()),
                    _ => Err(crate::values::err()),
                }
            })
            .is_ok()
        {
            return Ok(Self::Auto);
        }
        Self::parse(input, false, keyword)
    }
    pub fn compute(self, cx: &LengthContext) -> ComputedSize {
        match self {
            Self::Auto => ComputedSize::Auto,
            Self::Intrinsic(k) => ComputedSize::Intrinsic(k),
            Self::LengthPercentage(lp) => ComputedSize::LengthPercentage(lp.compute(cx)),
        }
    }
}

/// Computed `auto | <length-percentage>`; `Auto` also represents `none` for max sizes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ComputedSize {
    Auto,
    LengthPercentage(ComputedLengthPercentage),
    /// Resolved by layout where supported (block widths); elsewhere it acts as `auto`.
    Intrinsic(IntrinsicSize),
}

impl ComputedSize {
    pub const ZERO: ComputedSize =
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(0.0));
    pub fn resolve(self, basis: f32) -> Option<f32> {
        match self {
            Self::Auto | Self::Intrinsic(_) => None,
            Self::LengthPercentage(lp) => Some(lp.resolve(basis)),
        }
    }
    /// `auto`, or an intrinsic keyword (which behaves like `auto` unless layout
    /// handles it specifically).
    pub fn is_auto(self) -> bool {
        !matches!(self, Self::LengthPercentage(_))
    }
}

impl std::fmt::Display for ComputedSize {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto => f.write_str("auto"),
            Self::LengthPercentage(lp) => lp.fmt(f),
            Self::Intrinsic(IntrinsicSize::MinContent) => f.write_str("min-content"),
            Self::Intrinsic(IntrinsicSize::MaxContent) => f.write_str("max-content"),
            Self::Intrinsic(IntrinsicSize::FitContent) => f.write_str("fit-content"),
        }
    }
}

pub(crate) fn fmt_num(v: f32) -> String {
    let rounded = (v * 100.0).round() / 100.0;
    if rounded == rounded.trunc() {
        format!("{}", rounded as i64)
    } else {
        format!("{rounded}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn color(s: &str) -> Option<Rgba> {
        let mut p = Parser::new(s);
        match Color::parse(&mut p).ok()? {
            Color::Rgba(c) => Some(c),
            Color::CurrentColor => None,
        }
    }

    #[test]
    fn colors() {
        assert_eq!(color("red"), Some(Rgba::new(255, 0, 0, 255)));
        assert_eq!(color("#0f08"), Some(Rgba::new(0, 255, 0, 136)));
        assert_eq!(color("rgb(1 2 3 / 50%)"), Some(Rgba::new(1, 2, 3, 128)));
        assert_eq!(color("hsl(120 100% 25%)"), Some(Rgba::new(0, 128, 0, 255)));
        assert_eq!(color("oklch(62.8% 0.2577 29.23)").map(|c| c.r), Some(255));
        assert_eq!(color("lab(100 0 0)"), Some(Rgba::new(255, 255, 255, 255)));
        assert_eq!(color("transparent"), Some(Rgba::TRANSPARENT));
        assert_eq!(color("nonsense"), None);
    }

    fn lp(s: &str) -> Option<ComputedLengthPercentage> {
        let mut p = Parser::new(s);
        let v = LengthPercentage::parse(&mut p, true).ok()?;
        p.expect_exhausted().ok()?;
        let cx = LengthContext {
            font_size: 10.0,
            root_font_size: 16.0,
            viewport_width: 800.0,
            viewport_height: 600.0,
        };
        Some(v.compute(&cx))
    }

    #[test]
    fn calc() {
        assert_eq!(
            lp("calc(10px + 2em)"),
            Some(ComputedLengthPercentage::Px(30.0))
        );
        assert_eq!(
            lp("calc((1rem + 4px) * 2)"),
            Some(ComputedLengthPercentage::Px(40.0))
        );
        assert_eq!(
            lp("calc(50%)"),
            Some(ComputedLengthPercentage::Percent(50.0))
        );
        assert_eq!(lp("calc(100% - 20px)").unwrap().resolve(200.0), 180.0);
        assert_eq!(lp("min(100%, 500px)").unwrap().resolve(800.0), 500.0);
        assert_eq!(lp("min(100%, 500px)").unwrap().resolve(300.0), 300.0);
        assert_eq!(
            lp("max(10vw, 100px)"),
            Some(ComputedLengthPercentage::Px(100.0))
        );
        assert_eq!(
            lp("clamp(1rem, 2.5vw, 2rem)"),
            Some(ComputedLengthPercentage::Px(20.0))
        );
        assert!((lp("calc(100% / 3 - 2 * 1px)").unwrap().resolve(300.0) - 98.0).abs() < 0.001);
        assert!(lp("calc(10px + 2)").is_none());
        assert!(lp("calc(10px * 2px)").is_none());
        assert!(lp("calc(1px / 0)").is_none());
        assert!(lp("calc(5)").is_none());
        // Nested min/max/clamp shift and scale with their bounds.
        assert_eq!(
            lp("calc(clamp(1rem, 2.5vw, 2rem) + 2px)"),
            Some(ComputedLengthPercentage::Px(22.0))
        );
        assert_eq!(
            lp("calc(10px - min(5px, 1em) * 2)"),
            Some(ComputedLengthPercentage::Px(0.0))
        );
        assert_eq!(
            lp("calc(100px - clamp(10px, 50vw, 30px))"),
            Some(ComputedLengthPercentage::Px(70.0))
        );
        assert_eq!(
            lp("calc(min(100%, 200px) / 2)").unwrap().resolve(300.0),
            100.0
        );
        assert!(lp("calc(min(1px, 2px) + max(1px, 2px))").is_none());
    }
}
