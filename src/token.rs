//! Terminal grammars: literals (`StringEq!` / `StringEqCI!`), `char`,
//! [`CharClass`]es and [`StringOf`] / [`StringOf1`].

use either::Either::{self, Left, Right};
use std::fmt;
use std::ops::Range;

use crate::bnf::{Expr, Rules};
use crate::first::{ByteSet, Required, byte_set};
use crate::grammar::{Grammar, Parse, Print, Success};
use crate::state::{Expectation, Level, State};
use crate::{IntoInner, Raw, Vec1};

/// Matches one literal byte.
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ByteEq<const B: u8>;

/// A literal's bytes, built at compile time (stable Rust can't concatenate
/// `&'static [u8]` constants generically).
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct LiteralBuf {
    bytes: [u8; LiteralBuf::CAP],
    len: usize,
}

impl LiteralBuf {
    const CAP: usize = 256;

    const fn one(b: u8) -> LiteralBuf {
        let mut bytes = [0; LiteralBuf::CAP];
        bytes[0] = b;
        LiteralBuf { bytes, len: 1 }
    }

    const fn concat(self, other: LiteralBuf) -> LiteralBuf {
        assert!(
            self.len + other.len <= LiteralBuf::CAP,
            "literal over 256 bytes"
        );
        let mut out = self;
        let mut i = 0;
        while i < other.len {
            out.bytes[out.len + i] = other.bytes[i];
            i += 1;
        }
        out.len += other.len;
        out
    }

    const fn as_slice(&'static self) -> &'static [u8] {
        self.bytes.split_at(self.len).0
    }
}

/// The text of a [`Token`], as [`StringEq!`](crate::StringEq) or
/// [`StringEqCI!`](crate::StringEqCI) spells it in types: the bound that
/// names every token.
// Byte atoms. Only `Token` parses one, asserting when its `parse_at` is
// instantiated (so on build, not `cargo check`) that each case variant is
// whole chars, so the byte level keeps `Parse`'s char-boundary rule.
pub trait Literal: Copy + 'static + private::Sealed {
    /// Does any part match other cases (contain an `Either`)?
    #[doc(hidden)]
    const CASE_INSENSITIVE: bool;
    /// The literal's bytes.
    #[doc(hidden)]
    const BUF: LiteralBuf;
    /// `BUF` as a slice.
    #[doc(hidden)]
    const BYTES: &'static [u8] = Self::BUF.as_slice();
    /// The most bytes any of its case variants matches.
    #[doc(hidden)]
    const LONGEST: usize;
    /// Is each `Either` side whole chars?
    #[doc(hidden)]
    const WHOLE_CHARS: bool;
    /// The value matching `BYTES`.
    #[doc(hidden)]
    const DEFAULT: Self;
    /// The bytes it can start with.
    #[doc(hidden)]
    type Start: ByteSet;

    /// Match from `pos`: the value and the end.
    #[doc(hidden)]
    fn match_at<S: Success>(input: &[u8], pos: usize) -> Option<(S::Output<Self>, usize)>;

    /// Write the matched bytes to `out` from `at`, returning the new end.
    #[doc(hidden)]
    fn write(&self, out: &mut [u8], at: usize) -> usize;

    /// Where a match from `pos` ends, or else where it diverged.
    #[doc(hidden)]
    fn reach(input: &[u8], pos: usize) -> Result<usize, usize>;
}

mod private {
    use super::{ByteEq, Either};

    /// Only what `StringEq!` and `StringEqCI!` expand to are literals.
    pub trait Sealed {}
    impl<const B: u8> Sealed for ByteEq<B> {}
    impl<A: Sealed, B: Sealed> Sealed for (A, B) {}
    impl<A: Sealed, B: Sealed> Sealed for Either<A, B> {}
}

impl<const B: u8> Literal for ByteEq<B> {
    const CASE_INSENSITIVE: bool = false;
    const BUF: LiteralBuf = LiteralBuf::one(B);
    const LONGEST: usize = 1;
    const WHOLE_CHARS: bool = true;
    const DEFAULT: Self = ByteEq;
    type Start = byte_set::One<B>;

    #[inline(always)]
    fn match_at<S: Success>(input: &[u8], pos: usize) -> Option<(S::Output<Self>, usize)> {
        (input.get(pos) == Some(&B)).then(|| (S::output(|| ByteEq), pos + 1))
    }

    fn write(&self, out: &mut [u8], at: usize) -> usize {
        out[at] = B;
        at + 1
    }

    fn reach(input: &[u8], pos: usize) -> Result<usize, usize> {
        if input.get(pos) == Some(&B) {
            Ok(pos + 1)
        } else {
            Err(pos)
        }
    }
}

impl<A: Literal, B: Literal> Literal for (A, B) {
    const CASE_INSENSITIVE: bool = A::CASE_INSENSITIVE || B::CASE_INSENSITIVE;
    const BUF: LiteralBuf = A::BUF.concat(B::BUF);
    const LONGEST: usize = A::LONGEST + B::LONGEST;
    const WHOLE_CHARS: bool = A::WHOLE_CHARS && B::WHOLE_CHARS;
    const DEFAULT: Self = (A::DEFAULT, B::DEFAULT);
    type Start = A::Start;

    #[inline(always)]
    fn match_at<S: Success>(input: &[u8], pos: usize) -> Option<(S::Output<Self>, usize)> {
        let (a, pos) = A::match_at::<S>(input, pos)?;
        let (b, pos) = B::match_at::<S>(input, pos)?;
        Some((
            S::and_then(a, |a| S::and_then(b, |b| S::output(|| (a, b)))),
            pos,
        ))
    }

    fn write(&self, out: &mut [u8], at: usize) -> usize {
        let at = self.0.write(out, at);
        self.1.write(out, at)
    }

    fn reach(input: &[u8], pos: usize) -> Result<usize, usize> {
        B::reach(input, A::reach(input, pos)?)
    }
}

/// The left side is the literal: `StringEqCI!` puts each char first.
impl<A: Literal, B: Literal> Literal for Either<A, B> {
    const CASE_INSENSITIVE: bool = true;
    const BUF: LiteralBuf = A::BUF;
    const LONGEST: usize = if A::LONGEST > B::LONGEST {
        A::LONGEST
    } else {
        B::LONGEST
    };
    const WHOLE_CHARS: bool = A::WHOLE_CHARS
        && B::WHOLE_CHARS
        && std::str::from_utf8(A::BYTES).is_ok()
        && std::str::from_utf8(B::BYTES).is_ok();
    const DEFAULT: Self = Left(A::DEFAULT);
    type Start = byte_set::Union<A::Start, B::Start>;

    #[inline(always)]
    fn match_at<S: Success>(input: &[u8], pos: usize) -> Option<(S::Output<Self>, usize)> {
        if let Some((a, end)) = A::match_at::<S>(input, pos) {
            return Some((S::and_then(a, |a| S::output(|| Left(a))), end));
        }
        let (b, end) = B::match_at::<S>(input, pos)?;
        Some((S::and_then(b, |b| S::output(|| Right(b))), end))
    }

    fn write(&self, out: &mut [u8], at: usize) -> usize {
        match self {
            Left(a) => a.write(out, at),
            Right(b) => b.write(out, at),
        }
    }

    fn reach(input: &[u8], pos: usize) -> Result<usize, usize> {
        A::reach(input, pos).or_else(|a| B::reach(input, pos).map_err(|b| a.max(b)))
    }
}

/// A literal with one text: no case variants, so nothing is lost
/// converting it to `()`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "a case-insensitive literal has more than one text",
    note = "a unit variant converts a literal into `()` only if it has one text: use `StringEq!`, or keep the literal as a field"
)]
pub trait Unambiguous: Literal {}

impl<const B: u8> Unambiguous for ByteEq<B> {}

// Reported once for the whole literal, not once per cased char.
#[diagnostic::do_not_recommend]
impl<A: Unambiguous, B: Unambiguous> Unambiguous for (A, B) {}

/// A unit variant's `try_from_infallible = StringEq!("…")`.
impl<G: Unambiguous> From<Token<G>> for () {
    fn from(_: Token<G>) {}
}

/// The most bytes a literal's case variant takes: three per byte of its
/// text, the most any char's case mapping grows (`'ΐ'`: 2 bytes to 6).
const LONGEST_CAP: usize = 3 * LiteralBuf::CAP;

/// What [`StringEq!`](crate::StringEq) and [`StringEqCI!`](crate::StringEqCI)
/// expand to: the literal `G`, kept as matched. Each literal is a type of its
/// own, and `Token<G>` names them all, e.g. to implement a trait for every
/// one:
///
/// ```
/// # use tygr::*;
/// trait Canonical {
///     fn canonical(self) -> Self;
/// }
///
/// impl<G: Literal> Canonical for Token<G> {
///     fn canonical(self) -> Self {
///         Self::default()
///     }
/// }
///
/// type If = StringEqCI!("if");
/// assert_eq!(If::parse("IF").unwrap().canonical().print(), "if");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Token<G: Literal>(G);

impl<G: Literal> Parse for Token<G> {
    type First = Required<G::Start>;

    #[inline(always)]
    fn parse_at<S: Success, L: Level>(
        input: &str,
        pos: usize,
        state: State<L>,
    ) -> Option<(S::Output<Self>, usize)> {
        const {
            assert!(G::WHOLE_CHARS, "a literal must be whole chars");
            assert!(
                G::LONGEST <= LONGEST_CAP,
                "a literal's case variants take over 768 bytes"
            );
            // WHOLE_CHARS checks each case variant; TEXT checks the whole text.
            let _ = Self::TEXT;
        };
        let result = G::match_at::<S>(input.as_bytes(), pos);
        if result.is_none() {
            Self::expected(pos..diverged::<G>(input.as_bytes(), pos), state);
        }
        result.map(|(matched, end)| {
            (
                S::and_then(matched, |matched| S::output(|| Token(matched))),
                end,
            )
        })
    }

    fn to_bnf() -> Expr {
        Expr::Token {
            text: Self::TEXT.to_string(),
            case_insensitive: G::CASE_INSENSITIVE,
        }
    }

    fn visit_rules(_rules: &mut Rules) {}
}

impl<G: Literal> Print for Token<G> {
    fn print_to(&self, buf: &mut String) {
        if !G::CASE_INSENSITIVE {
            buf.push_str(Self::TEXT);
        } else if G::LONGEST <= 32 {
            // A short buffer for the usual keyword: zeroing 768 bytes shows.
            Self::push_variant(&self.0, &mut [0; 32], buf);
        } else {
            Self::push_variant(&self.0, &mut [0; LONGEST_CAP], buf);
        }
    }
}

impl<G: Literal> Token<G> {
    /// The literal's text.
    const TEXT: &'static str = match std::str::from_utf8(G::BYTES) {
        Ok(text) => text,
        Err(_) => panic!("a literal must be whole chars"),
    };

    /// Push the case variant `matched`, written into `bytes`: whole chars, by
    /// `WHOLE_CHARS`.
    fn push_variant(matched: &G, bytes: &mut [u8], buf: &mut String) {
        let len = matched.write(bytes, 0);
        buf.push_str(std::str::from_utf8(&bytes[..len]).expect("a literal is whole chars"));
    }

    /// Record the literal as expected where it diverged, having matched
    /// `range`, like a rejected validation.
    fn expected<L: Level>(range: Range<usize>, mut state: State<L>) {
        state.expect(range.end, || Expectation::Token {
            text: Self::TEXT,
            range,
        });
    }
}

/// Where literal `G` diverged from `input` at `pos`, backed out of any char
/// it matched only part of.
fn diverged<G: Literal>(input: &[u8], pos: usize) -> usize {
    // One byte long, it can only diverge at once: skip the rescan.
    if G::LONGEST == 1 {
        return pos;
    }
    let (Ok(mut end) | Err(mut end)) = G::reach(input, pos);
    while end > pos && input.get(end).is_some_and(|&byte| byte & 0xC0 == 0x80) {
        end -= 1;
    }
    end
}

impl<G: Literal> Default for Token<G> {
    fn default() -> Self {
        Token(G::DEFAULT)
    }
}

impl<G: Literal> fmt::Debug for Token<G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Token").field(&self.print()).finish()
    }
}

/// UTF-8 lead bytes.
#[doc(hidden)]
pub type NonAsciiStart = byte_set::Between<0xC2, 0xF4>;

/// Bytes that can start a char.
type CharStart = byte_set::Union<byte_set::Between<0x00, 0x7F>, NonAsciiStart>;

/// `char`'s name in errors and EBNF.
const ANY_CHAR: &str = "any";

/// Any one char. Fails at end of input.
impl Parse for char {
    type First = Required<CharStart>;

    #[inline(always)]
    fn parse_at<S: Success, L: Level>(
        input: &str,
        pos: usize,
        mut state: State<L>,
    ) -> Option<(S::Output<Self>, usize)> {
        match decode_char(input, pos) {
            Some((ch, end)) => Some((S::output(|| ch), end)),
            None => {
                state.expect(pos, || Expectation::CharClass(ANY_CHAR));
                None
            }
        }
    }

    fn to_bnf() -> Expr {
        Expr::CharClass(ANY_CHAR.to_string())
    }

    fn visit_rules(_rules: &mut Rules) {}
}

impl Print for char {
    fn print_to(&self, buf: &mut String) {
        buf.push(*self);
    }
}

/// The char at `pos` and its end; `None` at end of input, or mid-char (where
/// no grammar should be).
#[inline]
fn decode_char(input: &str, pos: usize) -> Option<(char, usize)> {
    let &lead = input.as_bytes().get(pos)?;
    if lead.is_ascii() {
        return Some((lead as char, pos + 1));
    }
    let ch = input.get(pos..)?.chars().next()?;
    Some((ch, pos + ch.len_utf8()))
}

/// A character class, defined by [`char_class!`](crate::char_class): the
/// grammar for one char satisfying a predicate.
///
/// ```
/// # use tygr::*;
/// char_class!(Digit, "digit", |ch| ch.is_ascii_digit());
///
/// assert_eq!(Digit::parse("7").unwrap().into_inner(), '7');
/// assert!(Digit::parse("x").is_err());
/// ```
pub trait CharClass: Grammar + ByteSet + IntoInner<char> {
    /// Does `ch` belong to this class?
    fn matches(ch: char) -> bool;

    /// Its name in errors and EBNF.
    const NAME: &'static str;

    /// Wrap `ch`, unchecked.
    fn new(ch: char) -> Self;
}

/// Define a [`CharClass`] from a `const` predicate, so its first bytes are
/// known at compile time. The type is a tuple struct over a `pub char`,
/// deriving `Debug`, `Copy`, `Eq` and `Hash`; the name (for errors and
/// EBNF) defaults to the type name:
///
/// ```
/// # use tygr::*;
/// char_class!(Digit, |ch| ch.is_ascii_digit()); // 'Digit'
/// char_class!(pub Hex, "hex", |ch| matches!(ch, '0'..='9' | 'a'..='f')); // 'hex'
///
/// #[derive(Grammar)]
/// struct Num(StringOf1<Digit>);
/// ```
///
/// For a predicate that can't be `const` (e.g. `char::is_alphabetic`),
/// validate a `char` instead:
///
/// ```
/// # use tygr::*;
/// #[derive(Grammar)]
/// #[tygr(validated)]
/// struct Letter(char);
///
/// impl Validate for Letter {
///     const REQUIREMENT: &'static str = "be a letter";
///     fn validate(&self) -> bool {
///         self.0.is_alphabetic()
///     }
/// }
///
/// assert!(Letter::parse("é").is_ok() && Letter::parse("1").is_err());
/// ```
#[macro_export]
macro_rules! char_class {
    ($vis:vis $class:ident, |$ch:ident| $pred:expr) => {
        $crate::char_class!($vis $class, ::core::stringify!($class), |$ch| $pred);
    };
    ($vis:vis $class:ident, $name:expr, |$ch:ident| $pred:expr) => {
        #[derive(
            ::core::fmt::Debug,
            ::core::clone::Clone,
            ::core::marker::Copy,
            ::core::cmp::PartialEq,
            ::core::cmp::Eq,
            ::core::hash::Hash
        )]
        $vis struct $class(pub char);

        impl $crate::CharClass for $class {
            fn matches($ch: char) -> bool { $pred }
            const NAME: &'static str = $name;
            fn new(ch: char) -> Self { $class(ch) }
        }

        impl $crate::IntoInner<char> for $class {
            fn into_inner(self) -> char { self.0 }
        }

        // First bytes: the ASCII ones that match, and every UTF-8 lead byte.
        impl $crate::first::ByteSet for $class {
            const BYTE_SET: $crate::first::byte_set::Set = {
                const fn __tygr_pred($ch: char) -> bool { $pred }
                let mut bytes =
                    <$crate::__private::NonAsciiStart as $crate::first::ByteSet>::BYTE_SET;
                let mut b = 0u8;
                while b < 0x80 {
                    if __tygr_pred(b as char) {
                        bytes = bytes.with(b);
                    }
                    b += 1;
                }
                bytes
            };
        }

        impl $crate::Parse for $class {
            type First = $crate::first::Required<$class>;

            #[inline(always)]
            fn parse_at<S: $crate::Success, L: $crate::Level>(
                input: &str,
                pos: usize,
                state: $crate::State<L>,
            ) -> ::core::option::Option<(S::Output<Self>, usize)> {
                $crate::__private::class_parse_at::<Self, S, L>(input, pos, state)
            }

            fn to_bnf() -> $crate::bnf::Expr {
                $crate::__private::class_to_bnf::<Self>()
            }

            fn visit_rules(_rules: &mut $crate::bnf::Rules) {}
        }

        impl $crate::Print for $class {
            fn print_to(&self, buf: &mut ::std::string::String) {
                buf.push(self.0)
            }
        }
    };
}

/// `Parse::parse_at` for a `char_class!` type.
#[doc(hidden)]
#[inline(always)]
pub fn class_parse_at<C: CharClass, S: Success, L: Level>(
    input: &str,
    pos: usize,
    mut state: State<L>,
) -> Option<(S::Output<C>, usize)> {
    let matched = match input.as_bytes().get(pos) {
        // The byte set is exact for ASCII: no decoding or predicate needed.
        Some(&b) if b.is_ascii() => C::BYTE_SET.contains(b).then_some((b as char, pos + 1)),
        _ => decode_char(input, pos).filter(|&(ch, _)| C::matches(ch)),
    };
    match matched {
        Some((ch, end)) => Some((S::output(|| C::new(ch)), end)),
        None => {
            state.expect(pos, || Expectation::CharClass(C::NAME));
            None
        }
    }
}

/// `Parse::to_bnf` for a `char_class!` type.
#[doc(hidden)]
pub fn class_to_bnf<C: CharClass>() -> Expr {
    Expr::CharClass(C::NAME.to_string())
}

/// Zero or more chars of class `C`, kept as text.
///
/// ```
/// # use tygr::*;
/// # char_class!(Space, "space", |ch| matches!(ch, ' ' | '\t'));
/// type Ws = StringOf<Space>;
/// ```
pub type StringOf<C> = Raw<Vec<C>>;

/// One or more chars of class `C`, kept as text.
///
/// ```
/// # use tygr::*;
/// # char_class!(Digit, "digit", |ch| ch.is_ascii_digit());
/// #[derive(Grammar)]
/// struct Number(StringOf1<Digit>);
/// ```
pub type StringOf1<C> = Raw<Vec1<C>>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::level;
    use crate::success::{Unit, Value};
    use crate::{StringEq, StringEqCI};

    type Bom = Token<(ByteEq<0xEF>, (ByteEq<0xBB>, ByteEq<0xBF>))>;

    #[test]
    fn literal_matches_and_prints_its_text() {
        let bom = Bom::parse_with::<Value, level::Max>("\u{FEFF}").unwrap();
        assert_eq!(bom.print(), "\u{FEFF}");
        assert!(Bom::parse_with::<Value, level::Max>("x").is_err());
    }

    #[test]
    fn no_char_is_found_mid_char() {
        // 'é' is 0xC3 0xA9: byte 1 is inside it.
        assert!(crate::state::probe(|state| char::parse_at::<Unit, _>("é", 1, state)).is_none());
    }

    #[test]
    fn literal_macros_expand_to_byte_atoms() {
        fn same<T>(_: T, _: T) {}
        same(
            <StringEq!("aé")>::default(),
            Token::<(ByteEq<b'a'>, (ByteEq<0xC3>, ByteEq<0xA9>))>::default(),
        );
        same(
            <StringEqCI!("a1")>::default(),
            Token::<(Either<ByteEq<b'a'>, ByteEq<b'A'>>, ByteEq<b'1'>)>::default(),
        );
    }
}
