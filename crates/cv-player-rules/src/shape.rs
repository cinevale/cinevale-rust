//! Picture shapes for the aspect ratio and crop (`PlayerView.qml:481`, `:495`).

use std::fmt;

/// The aspect ratios offered, as VLC's list ("" is Default).
pub const ASPECTS: [&str; 9] = ["", "16:9", "4:3", "1:1", "16:10", "2.21:1", "2.35:1", "2.39:1", "5:4"];
/// The crops offered, as VLC's list ("" is Default).
pub const CROPS: [&str; 11] = [
    "", "16:10", "16:9", "4:3", "1.85:1", "2.21:1", "2.35:1", "2.39:1", "5:3", "5:4", "1:1",
];

/// The narrowest and widest shape taken (width ÷ height). Wider than the C++ app's lists need, narrow enough that a
/// bad value can't make the picture's size absurd.
pub const RANGE: (f32, f32) = (0.1, 10.0);

/// Why a shape was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} isn't a picture shape like 16:9")]
pub struct BadShape(pub String);

/// A picture shape, width ÷ height, within [`RANGE`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shape(f32);

impl Shape {
    /// Reads `"16:9"` or `"2.35:1"`; `""` is the video's own shape (`None`).
    ///
    /// # Errors
    /// [`BadShape`] for anything else: no colon, numbers that aren't finite and above 0, a shape outside [`RANGE`].
    pub fn parse(text: &str) -> Result<Option<Self>, BadShape> {
        if text.is_empty() {
            return Ok(None);
        }
        let bad = || BadShape(text.chars().take(32).collect());
        let (w, h) = text.split_once(':').ok_or_else(bad)?;
        let (w, h): (f32, f32) = (w.parse().map_err(|_| bad())?, h.parse().map_err(|_| bad())?);
        let ratio = w / h;
        if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 && (RANGE.0..=RANGE.1).contains(&ratio)) {
            return Err(bad());
        }
        Ok(Some(Self(ratio)))
    }

    /// Width ÷ height.
    #[must_use]
    pub fn ratio(self) -> f32 {
        self.0
    }
}

impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.2}:1", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn shapes_read_and_odd_ones_are_refused() {
        assert_eq!(Shape::parse("").unwrap(), None);
        assert!((Shape::parse("16:9").unwrap().unwrap().ratio() - 16.0 / 9.0).abs() < 1e-6);
        assert!((Shape::parse("2.35:1").unwrap().unwrap().ratio() - 2.35).abs() < 1e-6);
        for bad in [
            "0:1", "1:0", "a:b", "16", ":", "16:", ":9", "NaN:1", "1:NaN", "inf:1", "-4:3", "100:1", "1:100", "16 :9",
        ] {
            assert!(Shape::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn every_offered_shape_reads() {
        for s in ASPECTS.iter().chain(CROPS.iter()) {
            assert!(Shape::parse(s).is_ok(), "{s}");
        }
    }

    proptest! {
        #[test]
        fn an_accepted_shape_is_finite_and_in_range(text in any::<String>()) {
            if let Ok(Some(shape)) = Shape::parse(&text) {
                prop_assert!(shape.ratio().is_finite());
                prop_assert!((RANGE.0..=RANGE.1).contains(&shape.ratio()));
            }
        }
    }
}
