//! CSS Transforms: 2D transform functions (3D functions are flattened to 2D).
use crate::values::{
    ComputedLengthPercentage, LengthContext, LengthPercentage, ParseResult, err, finite_number,
    parse_length,
};
use cssparser::{Parser, Token, match_ignore_ascii_case};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TransformFn<L> {
    Translate(L, L),
    Scale(f32, f32),
    /// Radians, clockwise.
    Rotate(f32),
    Skew(f32, f32),
    Matrix([f32; 6]),
}

pub type SpecifiedTransform = Vec<TransformFn<LengthPercentage>>;
pub type ComputedTransform = Vec<TransformFn<ComputedLengthPercentage>>;

fn angle<'i>(input: &mut Parser<'i>) -> ParseResult<f32> {
    match input.next()?.clone() {
        Token::Dimension { value, unit, .. } => Ok(match_ignore_ascii_case! { &unit,
            "deg" => value.to_radians(),
            "rad" => value,
            "grad" => (value * 0.9).to_radians(),
            "turn" => value * std::f32::consts::TAU,
            _ => return Err(err()),
        }),
        Token::Number { value: 0.0, .. } => Ok(0.0),
        _ => Err(err()),
    }
}

fn number_or_percent<'i>(input: &mut Parser<'i>) -> ParseResult<f32> {
    if let Ok(p) = input.try_parse(|i| i.expect_percentage()) {
        return Ok(p);
    }
    Ok(input.expect_number()?)
}

fn lp<'i>(input: &mut Parser<'i>) -> ParseResult<LengthPercentage> {
    LengthPercentage::parse(input, true)
}

fn comma<'i>(input: &mut Parser<'i>) -> bool {
    input.try_parse(|i| i.expect_comma()).is_ok()
}

pub fn parse_transform<'i>(input: &mut Parser<'i>) -> ParseResult<SpecifiedTransform> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }
    let zero = LengthPercentage::Percent(0.0);
    let mut list = Vec::new();
    while let Ok(name) = input.try_parse(|i| i.expect_function().cloned()) {
        let f = input.parse_nested_block(|i| -> ParseResult<TransformFn<LengthPercentage>> {
            Ok(match_ignore_ascii_case! { &name,
                "translate" => {
                    let x = lp(i)?;
                    let y = if comma(i) { lp(i)? } else { zero };
                    TransformFn::Translate(x, y)
                },
                "translatex" => TransformFn::Translate(lp(i)?, zero),
                "translatey" => TransformFn::Translate(zero, lp(i)?),
                "translatez" => { parse_length(i, true)?; TransformFn::Translate(zero, zero) },
                "translate3d" => {
                    let x = lp(i)?;
                    i.expect_comma()?;
                    let y = lp(i)?;
                    i.expect_comma()?;
                    parse_length(i, true)?;
                    TransformFn::Translate(x, y)
                },
                "scale" | "scale3d" => {
                    let x = number_or_percent(i)?;
                    let y = if comma(i) { number_or_percent(i)? } else { x };
                    if comma(i) { number_or_percent(i)?; }
                    TransformFn::Scale(x, y)
                },
                "scalex" => TransformFn::Scale(number_or_percent(i)?, 1.0),
                "scaley" => TransformFn::Scale(1.0, number_or_percent(i)?),
                "scalez" => { i.expect_number()?; TransformFn::Scale(1.0, 1.0) },
                "rotate" | "rotatez" => TransformFn::Rotate(angle(i)?),
                // Rotations about x/y and perspective have no 2D effect here.
                "rotatex" | "rotatey" => { angle(i)?; TransformFn::Scale(1.0, 1.0) },
                "rotate3d" => {
                    let (x, _, y, _, z) = (i.expect_number()?, i.expect_comma()?, i.expect_number()?, i.expect_comma()?, i.expect_number()?);
                    i.expect_comma()?;
                    let a = angle(i)?;
                    if x == 0.0 && y == 0.0 && z != 0.0 { TransformFn::Rotate(a * z.signum()) } else { TransformFn::Scale(1.0, 1.0) }
                },
                "perspective" => { while i.next().is_ok() {} TransformFn::Scale(1.0, 1.0) },
                "skew" => {
                    let x = angle(i)?;
                    let y = if comma(i) { angle(i)? } else { 0.0 };
                    TransformFn::Skew(x, y)
                },
                "skewx" => TransformFn::Skew(angle(i)?, 0.0),
                "skewy" => TransformFn::Skew(0.0, angle(i)?),
                "matrix" => {
                    let mut m = [0.0; 6];
                    for (k, slot) in m.iter_mut().enumerate() {
                        if k > 0 { i.expect_comma()?; }
                        *slot = i.expect_number()?;
                    }
                    TransformFn::Matrix(m)
                },
                "matrix3d" => {
                    let mut v = [0.0f32; 16];
                    for (k, slot) in v.iter_mut().enumerate() {
                        if k > 0 { i.expect_comma()?; }
                        *slot = i.expect_number()?;
                    }
                    // Column-major 4x4: take the 2D affine part.
                    TransformFn::Matrix([v[0], v[1], v[4], v[5], v[12], v[13]])
                },
                _ => return Err(err()),
            })
        })?;
        list.push(f);
    }
    if list.is_empty() || !input.is_exhausted() {
        return Err(err());
    }
    Ok(list)
}

/// The `translate` property: `none | <lp> [<lp> [<length>]]`.
pub fn parse_translate_property<'i>(input: &mut Parser<'i>) -> ParseResult<SpecifiedTransform> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }
    let x = lp(input)?;
    let y = input
        .try_parse(lp)
        .unwrap_or(LengthPercentage::Percent(0.0));
    let _ = input.try_parse(|i| parse_length(i, true));
    Ok(vec![TransformFn::Translate(x, y)])
}

/// The `scale` property: `none | <number-percentage>{1,3}`.
pub fn parse_scale_property<'i>(input: &mut Parser<'i>) -> ParseResult<SpecifiedTransform> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }
    let x = number_or_percent(input)?;
    let y = input.try_parse(number_or_percent).unwrap_or(x);
    let _ = input.try_parse(number_or_percent);
    Ok(vec![TransformFn::Scale(x, y)])
}

/// The `rotate` property: `none | <angle> | z <angle>` (other axes ignored).
pub fn parse_rotate_property<'i>(input: &mut Parser<'i>) -> ParseResult<SpecifiedTransform> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }
    let _ = input.try_parse(|i| i.expect_ident_matching("z"));
    Ok(vec![TransformFn::Rotate(angle(input)?)])
}

pub fn compute(list: &SpecifiedTransform, cx: &LengthContext) -> ComputedTransform {
    list.iter()
        .map(|f| match *f {
            TransformFn::Translate(x, y) => TransformFn::Translate(x.compute(cx), y.compute(cx)),
            TransformFn::Scale(x, y) => TransformFn::Scale(finite_number(x), finite_number(y)),
            TransformFn::Rotate(a) => TransformFn::Rotate(finite_number(a)),
            TransformFn::Skew(x, y) => TransformFn::Skew(finite_number(x), finite_number(y)),
            TransformFn::Matrix(m) => TransformFn::Matrix(m.map(finite_number)),
        })
        .collect()
}

/// 2D affine matrix `[a, b, c, d, e, f]` mapping (x, y) to (a·x + c·y + e, b·x + d·y + f).
pub type Matrix = [f32; 6];

pub fn multiply(m: Matrix, n: Matrix) -> Matrix {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

/// The matrix of a transform list for a reference box of `width`×`height` (percentages).
pub fn to_matrix(list: &ComputedTransform, width: f32, height: f32) -> Matrix {
    let mut m: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for f in list {
        let n = match *f {
            TransformFn::Translate(x, y) => {
                [1.0, 0.0, 0.0, 1.0, x.resolve(width), y.resolve(height)]
            }
            TransformFn::Scale(x, y) => [x, 0.0, 0.0, y, 0.0, 0.0],
            TransformFn::Rotate(a) => [a.cos(), a.sin(), -a.sin(), a.cos(), 0.0, 0.0],
            TransformFn::Skew(x, y) => [1.0, y.tan(), x.tan(), 1.0, 0.0, 0.0],
            TransformFn::Matrix(mm) => mm,
        };
        // Products of large factors overflow; layout and raster need finite matrices.
        m = multiply(m, n.map(finite_number)).map(finite_number);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(css: &str) -> Option<SpecifiedTransform> {
        parse_transform(&mut Parser::new(css)).ok()
    }

    #[test]
    fn parsing_and_matrices() {
        assert_eq!(parse("none"), Some(vec![]));
        assert_eq!(
            parse("translate(-50%, 10px) rotate(90deg)").map(|l| l.len()),
            Some(2)
        );
        assert!(parse("translate(10px").is_none() || parse("translateX()").is_none());
        assert!(parse("wobble(1)").is_none());
        let cx = LengthContext {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport_width: 800.0,
            viewport_height: 600.0,
        };
        let m = to_matrix(
            &compute(&parse("translate(-50%, -50%)").unwrap(), &cx),
            200.0,
            100.0,
        );
        assert_eq!(m, [1.0, 0.0, 0.0, 1.0, -100.0, -50.0]);
        let r = to_matrix(&compute(&parse("rotate(90deg)").unwrap(), &cx), 0.0, 0.0);
        assert!((r[0]).abs() < 1e-6 && (r[1] - 1.0).abs() < 1e-6, "{r:?}");
        let s = to_matrix(
            &compute(&parse("scale(2) translateX(10px)").unwrap(), &cx),
            0.0,
            0.0,
        );
        assert_eq!(s[4], 20.0);
    }
}
