//! [`Number`] and the shortest round-trip float text shared by the writer.

use core::fmt;
use core::hash::{Hash, Hasher};

/// A finite JSON number: an unsigned or negative integer, or a float.
#[derive(Clone, Copy)]
pub struct Number(pub(crate) N);

#[derive(Clone, Copy)]
pub(crate) enum N {
    /// Always non-negative.
    PosInt(u64),
    /// Always negative.
    NegInt(i64),
    /// Always finite.
    Float(f64),
}

impl Number {
    /// A float number, or `None` if `f` is NaN or infinite.
    pub fn from_f64(f: f64) -> Option<Self> {
        f.is_finite().then_some(Self(N::Float(f)))
    }

    /// A float number from an `f32`, or `None` if it is NaN or infinite.
    pub fn from_f32(f: f32) -> Option<Self> {
        Self::from_f64(f64::from(f))
    }

    /// Whether this is an integer that fits `i64`.
    pub fn is_i64(&self) -> bool {
        match self.0 {
            N::PosInt(u) => i64::try_from(u).is_ok(),
            N::NegInt(_) => true,
            N::Float(_) => false,
        }
    }

    /// Whether this is a non-negative integer.
    pub fn is_u64(&self) -> bool {
        matches!(self.0, N::PosInt(_))
    }

    /// Whether this is stored as a float.
    pub fn is_f64(&self) -> bool {
        matches!(self.0, N::Float(_))
    }

    /// The integer as `i64`, if it is one and fits.
    pub fn as_i64(&self) -> Option<i64> {
        match self.0 {
            N::PosInt(u) => i64::try_from(u).ok(),
            N::NegInt(i) => Some(i),
            N::Float(_) => None,
        }
    }

    /// The integer as `u64`, if it is a non-negative one.
    pub fn as_u64(&self) -> Option<u64> {
        match self.0 {
            N::PosInt(u) => Some(u),
            N::NegInt(_) | N::Float(_) => None,
        }
    }

    /// The number as `f64`; large integers round to the nearest float.
    #[expect(
        clippy::cast_precision_loss,
        reason = "f64 conversion is documented as lossy"
    )]
    pub fn as_f64(&self) -> Option<f64> {
        Some(match self.0 {
            N::PosInt(u) => u as f64,
            N::NegInt(i) => i as f64,
            N::Float(f) => f,
        })
    }

    /// The number as `i128`, if it is an integer.
    pub fn as_i128(&self) -> Option<i128> {
        match self.0 {
            N::PosInt(u) => Some(i128::from(u)),
            N::NegInt(i) => Some(i128::from(i)),
            N::Float(_) => None,
        }
    }

    /// An integer number from an `i128`, or `None` outside the `i64`/`u64` range.
    pub fn from_i128(i: i128) -> Option<Self> {
        if let Ok(u) = u64::try_from(i) {
            Some(Self(N::PosInt(u)))
        } else {
            i64::try_from(i).ok().map(|i| Self(N::NegInt(i)))
        }
    }
}

impl PartialEq for Number {
    fn eq(&self, other: &Self) -> bool {
        match (self.0, other.0) {
            (N::PosInt(a), N::PosInt(b)) => a == b,
            (N::NegInt(a), N::NegInt(b)) => a == b,
            (N::Float(a), N::Float(b)) => a == b,
            _ => false,
        }
    }
}

// Floats are always finite, so equality is reflexive.
impl Eq for Number {}

impl Hash for Number {
    fn hash<H: Hasher>(&self, h: &mut H) {
        match self.0 {
            N::PosInt(u) => {
                h.write_u8(0);
                u.hash(h);
            }
            N::NegInt(i) => {
                h.write_u8(1);
                i.hash(h);
            }
            N::Float(f) => {
                h.write_u8(2);
                // 0.0 and -0.0 are equal, so they must hash alike.
                if f == 0.0 { 0u64 } else { f.to_bits() }.hash(h);
            }
        }
    }
}

macro_rules! from_unsigned {
    ($($ty:ty)*) => {$(
        impl From<$ty> for Number {
            #[allow(clippy::cast_lossless, reason = "usize has no From into u64")]
            fn from(u: $ty) -> Self {
                Self(N::PosInt(u as u64))
            }
        }
    )*};
}
macro_rules! from_signed {
    ($($ty:ty)*) => {$(
        impl From<$ty> for Number {
            #[allow(clippy::cast_sign_loss, clippy::cast_lossless, reason = "checked non-negative; isize has no From into i64")]
            fn from(i: $ty) -> Self {
                if i < 0 {
                    Self(N::NegInt(i as i64))
                } else {
                    Self(N::PosInt(i as u64))
                }
            }
        }
    )*};
}
from_unsigned!(u8 u16 u32 u64 usize);
from_signed!(i8 i16 i32 i64 isize);

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            N::PosInt(u) => fmt::Display::fmt(&u, f),
            N::NegInt(i) => fmt::Display::fmt(&i, f),
            N::Float(x) => f.write_str(FloatText::f64(x).as_str()),
        }
    }
}

impl fmt::Debug for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Number({self})")
    }
}

impl core::str::FromStr for Number {
    type Err = super::JsonSerdeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        super::from_str(s)
    }
}

/// Shortest round-trip text of a finite float, laid out exactly as
/// `serde_json` writes it (both use `zmij`): `1.0`, `0.001`, `1e-7`, `1.5e+300`.
pub(crate) struct FloatText {
    buf: [u8; 32],
    len: usize,
}

impl FloatText {
    pub(crate) fn f64(x: f64) -> Self {
        Self::copy(zmij::Buffer::new().format_finite(x))
    }

    pub(crate) fn f32(x: f32) -> Self {
        Self::copy(zmij::Buffer::new().format_finite(x))
    }

    fn copy(text: &str) -> Self {
        let mut out = Self {
            buf: [0; 32],
            len: text.len().min(32),
        };
        if let (Some(dst), Some(src)) = (out.buf.get_mut(..out.len), text.as_bytes().get(..out.len))
        {
            dst.copy_from_slice(src);
        }
        out
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        self.buf.get(..self.len).unwrap_or_default()
    }

    pub(crate) fn as_str(&self) -> &str {
        core::str::from_utf8(self.as_bytes()).unwrap_or("0.0")
    }
}
