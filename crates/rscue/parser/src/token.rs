//! Lexical token definitions and operator precedence for the CUE language.

use std::fmt;

use rscue_core::{Span, Spanned};

/// Classification of a single CUE lexical token.
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// End of input.
    Eof = 0,
    /// Line comment (`// ...`), emitted only when comment scanning is enabled.
    Comment,
    /// Attribute (`@name(balanced_tokens)`).
    Attr,
    /// Unrecognized or malformed character/sequence.
    Illegal,

    // Identifiers and literals
    /// Identifier (`foo`, `#Def`, `_hidden`, `_#hiddenDef`, `_`, `$foo`).
    Ident,
    /// Integer literal (`42`, `0xBad_Face`, `0o755`, `0b1010`, `1.5G`, `1.3Ki`).
    Int,
    /// Decimal floating-point literal (`1.`, `.5`, `1e6`, `2.718`).
    Float,
    /// Complete double-quoted string literal (`"..."`, `"""..."""`, `#"..."#`).
    String,
    /// Complete single-quoted bytes literal (`'...'`, `'''...'''`, `#'...'#`).
    Bytes,
    /// Opening or continuing segment of a string/bytes interpolation ending with `(`.
    Interpolation,
    /// Bottom literal (`_|_`).
    Bottom,

    // Keywords
    /// `package`
    KwPackage,
    /// `import`
    KwImport,
    /// `for`
    KwFor,
    /// `in`
    KwIn,
    /// `if`
    KwIf,
    /// `let`
    KwLet,
    /// `null`
    KwNull,
    /// `true`
    KwTrue,
    /// `false`
    KwFalse,

    // Operators and delimiters
    /// `+`
    Plus,
    /// `-`
    Minus,
    /// `*`
    Star,
    /// `/`
    Slash,
    /// `&`
    Amp,
    /// `&&`
    AmpAmp,
    /// `|`
    Pipe,
    /// `||`
    PipePipe,
    /// `==`
    EqEq,
    /// `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `=~`
    Match,
    /// `!~`
    NotMatch,
    /// `!`
    Bang,
    /// `=`
    Eq,
    /// `:`
    Colon,
    /// `?`
    Question,
    /// `~` (CUE v0.18 postfix alias)
    Tilde,
    /// `...`
    Ellipsis,
    /// `.`
    Dot,
    /// `,` (explicit or automatically inserted at newline/EOF)
    Comma,
    /// `;`
    Semicolon,
    /// `(`
    LParen,
    /// `)`
    RParen,
    /// `[`
    LBracket,
    /// `]`
    RBracket,
    /// `{`
    LBrace,
    /// `}`
    RBrace,
}

impl TokenKind {
    /// Returns the canonical textual representation for fixed tokens/operators/keywords.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Eof => "<eof>",
            Self::Comment => "<comment>",
            Self::Attr => "<attribute>",
            Self::Illegal => "<illegal>",
            Self::Ident => "<ident>",
            Self::Int => "<int>",
            Self::Float => "<float>",
            Self::String => "<string>",
            Self::Bytes => "<bytes>",
            Self::Interpolation => "<interpolation>",
            Self::Bottom => "_|_",
            Self::KwPackage => "package",
            Self::KwImport => "import",
            Self::KwFor => "for",
            Self::KwIn => "in",
            Self::KwIf => "if",
            Self::KwLet => "let",
            Self::KwNull => "null",
            Self::KwTrue => "true",
            Self::KwFalse => "false",
            Self::Plus => "+",
            Self::Minus => "-",
            Self::Star => "*",
            Self::Slash => "/",
            Self::Amp => "&",
            Self::AmpAmp => "&&",
            Self::Pipe => "|",
            Self::PipePipe => "||",
            Self::EqEq => "==",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::Match => "=~",
            Self::NotMatch => "!~",
            Self::Bang => "!",
            Self::Eq => "=",
            Self::Colon => ":",
            Self::Question => "?",
            Self::Tilde => "~",
            Self::Ellipsis => "...",
            Self::Dot => ".",
            Self::Comma => ",",
            Self::Semicolon => ";",
            Self::LParen => "(",
            Self::RParen => ")",
            Self::LBracket => "[",
            Self::RBracket => "]",
            Self::LBrace => "{",
            Self::RBrace => "}",
        }
    }

    /// Returns `true` if this token is one of CUE's keywords.
    #[inline]
    #[must_use]
    pub const fn is_keyword(self) -> bool {
        matches!(
            self,
            Self::KwPackage
                | Self::KwImport
                | Self::KwFor
                | Self::KwIn
                | Self::KwIf
                | Self::KwLet
                | Self::KwNull
                | Self::KwTrue
                | Self::KwFalse
        )
    }

    /// Returns `true` if this keyword represents a literal value (`null`, `true`, `false`).
    #[inline]
    #[must_use]
    pub const fn is_value_keyword(self) -> bool {
        matches!(self, Self::KwNull | Self::KwTrue | Self::KwFalse)
    }

    /// Returns `true` if this token is an identifier or non-value keyword usable as an ident reference.
    #[inline]
    #[must_use]
    pub const fn is_ident_like(self) -> bool {
        matches!(
            self,
            Self::Ident
                | Self::KwPackage
                | Self::KwImport
                | Self::KwFor
                | Self::KwIn
                | Self::KwIf
                | Self::KwLet
        )
    }

    /// Returns `true` if this token is any identifier, keyword, or literal.
    #[inline]
    #[must_use]
    pub const fn is_literal(self) -> bool {
        matches!(
            self,
            Self::Ident
                | Self::Int
                | Self::Float
                | Self::String
                | Self::Bytes
                | Self::Interpolation
                | Self::Bottom
                | Self::KwNull
                | Self::KwTrue
                | Self::KwFalse
        )
    }

    /// Returns `true` if this token can appear as a prefix unary operator.
    #[inline]
    #[must_use]
    pub const fn is_unary_op(self) -> bool {
        matches!(
            self,
            Self::Plus
                | Self::Minus
                | Self::Bang
                | Self::Star
                | Self::Lt
                | Self::Le
                | Self::Gt
                | Self::Ge
                | Self::Ne
                | Self::Match
                | Self::NotMatch
        )
    }

    /// Returns the CUE binary operator precedence (`1..=7`), or `0` if not a binary operator.
    ///
    /// Precedence levels per CUE specification:
    /// - `7`: `*`, `/`
    /// - `6`: `+`, `-`
    /// - `5`: `==`, `!=`, `<`, `<=`, `>`, `>=`, `=~`, `!~`
    /// - `4`: `&&`
    /// - `3`: `||`
    /// - `2`: `&`
    /// - `1`: `|`
    #[inline]
    #[must_use]
    pub const fn binary_precedence(self) -> u8 {
        match self {
            Self::Pipe => 1,
            Self::Amp => 2,
            Self::PipePipe => 3,
            Self::AmpAmp => 4,
            Self::EqEq
            | Self::Ne
            | Self::Lt
            | Self::Le
            | Self::Gt
            | Self::Ge
            | Self::Match
            | Self::NotMatch => 5,
            Self::Plus | Self::Minus => 6,
            Self::Star | Self::Slash => 7,
            _ => 0,
        }
    }

    /// Returns `true` if an automatic comma is inserted after this token at EOL/EOF.
    ///
    /// Matches the CUE spec + required marker `!` handling (distinct from `!=` and `!~`):
    /// identifier, keyword, `_|_`, number, string/bytes (closing segment), `)`, `]`, `}`, `?`, `!`, `...`, `@attr(...)`, `;`.
    #[inline]
    #[must_use]
    pub const fn triggers_comma(self) -> bool {
        matches!(
            self,
            Self::Ident
                | Self::KwPackage
                | Self::KwImport
                | Self::KwFor
                | Self::KwIn
                | Self::KwIf
                | Self::KwLet
                | Self::KwNull
                | Self::KwTrue
                | Self::KwFalse
                | Self::Bottom
                | Self::Int
                | Self::Float
                | Self::String
                | Self::Bytes
                | Self::Attr
                | Self::RParen
                | Self::RBracket
                | Self::RBrace
                | Self::Question
                | Self::Bang
                | Self::Ellipsis
                | Self::Semicolon
        )
    }

    /// Returns `true` if a `float_lit` or `si_lit` may NOT immediately follow this token per the CUE spec.
    ///
    /// Note: clause introducers (`if`, `in`, `for`, `let`, `package`, `import`) may precede
    /// expressions like `if .5 < 1` or `if 1.5 > 0`, whereas value-ending tokens disallow
    /// a directly following `float_lit` or `si_lit`.
    #[inline]
    #[must_use]
    pub const fn disallows_float_or_si(self) -> bool {
        matches!(
            self,
            Self::Ident
                | Self::KwNull
                | Self::KwTrue
                | Self::KwFalse
                | Self::Bottom
                | Self::Int
                | Self::Float
                | Self::String
                | Self::Bytes
                | Self::Attr
                | Self::RParen
                | Self::RBracket
                | Self::RBrace
                | Self::Question
                | Self::Dot
        )
    }
}

impl fmt::Display for TokenKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Compact bitflags carrying lexical metadata on a [`Token`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TokenFlags(u8);

impl TokenFlags {
    /// The none constant.
    pub const NONE: Self = Self(0);
    /// Token is a `Comma` automatically inserted at newline or EOF.
    pub const ELIDED_COMMA: Self = Self(1 << 0);
    /// String/interpolation literal uses single quotes (`'...'` bytes literal).
    pub const BYTES: Self = Self(1 << 1);
    /// String/bytes literal uses triple quotes (`"""..."""` or `'''...'''`).
    pub const MULTILINE: Self = Self(1 << 2);
    /// String/bytes literal uses hash delimiters (`#"..."#`, etc.).
    pub const HASH_DELIM: Self = Self(1 << 3);
    /// Raw literal slice contains `\r` characters to be discarded.
    pub const HAS_CR: Self = Self(1 << 4);
    /// Raw literal slice contains `\` escape sequences.
    pub const HAS_ESCAPE: Self = Self(1 << 5);

    /// Returns `true` if `flag` is set.
    #[inline]
    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    /// Returns `self` with `flag` set.
    #[inline]
    #[must_use]
    pub const fn with(self, flag: Self) -> Self {
        Self(self.0 | flag.0)
    }
}

/// Zero-copy lexical token borrowing directly from the input source `&'src str`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Token<'src> {
    /// The kind.
    pub kind: TokenKind,
    /// The slice.
    pub slice: &'src str,
    /// The span.
    pub span: Span,
    /// The flags.
    pub flags: TokenFlags,
}

/// Arguments for [`new`].
pub struct TokenNewArgs<'src> {
    /// The `kind` argument.
    pub kind: TokenKind,
    /// The `slice` argument.
    pub slice: &'src str,
    /// The `span` argument.
    pub span: Span,
    /// The `flags` argument.
    pub flags: TokenFlags,
}

impl<'src> Token<'src> {
    /// Constructs a new [`Token`].
    #[inline]
    #[must_use]
    pub const fn new(
        TokenNewArgs {
            kind,
            slice,
            span,
            flags,
        }: TokenNewArgs<'src>,
    ) -> Self {
        Self {
            kind,
            slice,
            span,
            flags,
        }
    }

    /// Returns `true` if this token is an automatically inserted newline/EOF comma.
    #[inline]
    #[must_use]
    pub const fn is_elided_comma(&self) -> bool {
        self.kind as u8 == TokenKind::Comma as u8 && self.flags.contains(TokenFlags::ELIDED_COMMA)
    }

    /// Returns `true` if this token is an explicit `,` in source.
    #[inline]
    #[must_use]
    pub const fn is_explicit_comma(&self) -> bool {
        self.kind as u8 == TokenKind::Comma as u8 && !self.flags.contains(TokenFlags::ELIDED_COMMA)
    }

    /// Returns `true` if this string/interpolation token originates from single-quoted bytes (`'...'`).
    #[inline]
    #[must_use]
    pub const fn is_bytes(&self) -> bool {
        self.flags.contains(TokenFlags::BYTES)
    }

    /// Returns `true` if this string/bytes/interpolation token uses multiline triple quotes.
    #[inline]
    #[must_use]
    pub const fn is_multiline(&self) -> bool {
        self.flags.contains(TokenFlags::MULTILINE)
    }

    /// Returns `true` if a plain single-line string/bytes token has no escapes, hashes, or CRs.
    #[inline]
    #[must_use]
    pub const fn is_simple_string(&self) -> bool {
        !self.flags.contains(TokenFlags::MULTILINE)
            && !self.flags.contains(TokenFlags::HASH_DELIM)
            && !self.flags.contains(TokenFlags::HAS_CR)
            && !self.flags.contains(TokenFlags::HAS_ESCAPE)
    }
}

impl Spanned for Token<'_> {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Maps an identifier slice to its keyword [`TokenKind`] or [`TokenKind::Ident`].
#[inline]
#[must_use]
pub fn lookup_keyword(ident: &str) -> TokenKind {
    match ident.as_bytes() {
        b"package" => TokenKind::KwPackage,
        b"import" => TokenKind::KwImport,
        b"for" => TokenKind::KwFor,
        b"in" => TokenKind::KwIn,
        b"if" => TokenKind::KwIf,
        b"let" => TokenKind::KwLet,
        b"null" => TokenKind::KwNull,
        b"true" => TokenKind::KwTrue,
        b"false" => TokenKind::KwFalse,
        _ => TokenKind::Ident,
    }
}
