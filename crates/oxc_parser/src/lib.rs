//! Oxc Parser for JavaScript and TypeScript
//!
//! Oxc's [`Parser`] has full support for
//! - The latest stable ECMAScript syntax
//! - TypeScript
//! - JSX and TSX
//! - [Stage 3 Decorators](https://github.com/tc39/proposal-decorator-metadata)
//!
//! # Usage
//!
//! The parser has a minimal API with three inputs (a [memory arena](oxc_allocator::Allocator), a
//! source string, and a [`SourceType`]) and one return struct (a [ParserReturn]).
//! Create a [`Source`] from the inputs, and call [`Source::parse`].
//!
//! ```rust,ignore
//! let parser_return = Source::from_str(&source_text, source_type, &allocator).parse();
//! ```
//!
//! # Abstract Syntax Tree (AST)
//! Oxc's AST is located in a separate [`oxc_ast`] crate. You can find type definitions for AST
//! nodes [here][`oxc_ast::ast`].
//!
//! # Performance
//!
//! The following optimization techniques are used:
//! * AST is allocated in a memory arena ([oxc_allocator](https://docs.rs/oxc_allocator)) for fast AST drop
//! * [`oxc_span::Span`] offsets uses `u32` instead of `usize`
//! * Scope binding, symbol resolution and complicated syntax errors are not done in the parser,
//! they are delegated to the [semantic analyzer](https://docs.rs/oxc_semantic)
//!
//! <div class="warning">
//! Because [`oxc_span::Span`] uses `u32` instead of `usize`, Oxc can only parse files up
//! to 4 GiB in size. This shouldn't be a limitation in almost all cases.
//! </div>
//!
//! # Examples
//!
//! <https://github.com/oxc-project/oxc/blob/main/crates/oxc_parser/examples/parser.rs>
//!
//! ```rust,ignore
#![doc = include_str!("../examples/parser.rs")]
//! ```
//!
//! ### Parsing TSX
//! ```rust,ignore
#![doc = include_str!("../examples/parser_tsx.rs")]
//! ```
//!
//! # Visitor
//!
//! See [`Visit`](http://docs.rs/oxc_ast_visit) and [`VisitMut`](http://docs.rs/oxc_ast_visit).
//!
//! # Visiting without a visitor
//!
//! For ad-hoc tasks, the semantic analyzer can be used to get a parent pointing tree with untyped nodes,
//! the nodes can be iterated through a sequential loop.
//!
//! ```rust,ignore
//! for node in semantic.nodes().iter() {
//!     match node.kind() {
//!         // check node
//!     }
//! }
//! ```
//!
//! See [full linter example](https://github.com/Boshen/oxc/blob/ab2ef4f89ba3ca50c68abb2ca43e36b7793f3673/crates/oxc_linter/examples/linter.rs#L38-L39)

use std::any::Any;

mod ast_builder;
#[cfg(debug_assertions)]
mod check_pointers;
mod comment_attachment;
pub mod config;
mod context;
mod cursor;
mod error_handler;
mod list;
mod modifiers;
mod module_record;
mod source;
mod state;
mod top_level_await;

mod js;
mod jsx;
mod ts;

mod diagnostics;

#[cfg(debug_assertions)]
mod generated {
    mod check_pointers;
}

// Expose lexer only in benchmarks
#[cfg(not(feature = "benchmarking"))]
mod lexer;
#[cfg(feature = "benchmarking")]
#[doc(hidden)]
pub mod lexer;

use oxc_allocator::{Allocator, ArenaBox, ArenaVec, Dummy, GetAllocator};
use oxc_ast::{
    ast::{Comment, Expression, Program, Statement},
    builder::GetAstBuilder,
};
use oxc_data_structures::brands::{BrandOrigin, BrandScope, Unbranded};
use oxc_diagnostics::{Diagnostics, OxcDiagnostic};
use oxc_span::{SourceType, Span};
use oxc_syntax::{module_record::ModuleRecord, node::NodeIdCounter};

use crate::{
    ast_builder::ParserAstBuilder,
    comment_attachment::CommentAttacher,
    config::{NoTokensParserConfig, ParserConfig, RuntimeParserConfig, TokensParserConfig},
    context::{Context, StatementContext},
    diagnostics::ParserDiagnostic,
    error_handler::FatalError,
    lexer::Lexer,
    module_record::ModuleRecordBuilder,
    source::ValidSource,
    state::ParserState,
};
pub use crate::{
    lexer::{Kind, Token},
    source::{Source, SourceFileError},
};

/// Maximum length of source which can be parsed (in bytes).
/// ~4 GiB on 64-bit systems, ~2 GiB on 32-bit systems.
//
// Length is constrained by 2 factors:
// 1. `Span`'s `start` and `end` are `u32`s, which limits length to `u32::MAX` bytes.
// 2. Rust's allocator APIs limit allocations to `isize::MAX`.
//    https://doc.rust-lang.org/std/alloc/struct.Layout.html#method.from_size_align
//
// The limit is 256 bytes below Rust's limit:
//
// 1. `oxc_lexer` will require source text to be followed by 64 bytes of padding.
//    This means *padded* length can fit in a `u32`.
//    256 instead of 64 to leave headroom, in case the padding requirement expands in future.
// 2. Counts of tokens, comments and errors are all bounded by source length plus a small constant,
//    so they can be stored as `u32`s without any possibility of overflow.
// 3. No real `Span` can have `start` or `end` of `u32::MAX`, so such a `Span` can be used as a sentinel.
//    `oxc_transformer`'s styled-components plugin relies on this.
// 4. Source is allocated in the arena, which adds the overhead of the allocator's chunk footer
//    (metadata). The total allocation still needs to be below the system limit.
const MAX_LEN: usize = cfg_select! {
    target_pointer_width = "64" => u32::MAX as usize - PADDING_HEADROOM,
    _ => isize::MAX as usize - PADDING_HEADROOM,
};

const PADDING_HEADROOM: usize = 256;
const _: () = assert!(PADDING_HEADROOM >= Source::PADDING);

static MAX_LEN_ERROR: &str = cfg_select! {
    target_pointer_width = "64" => "Source length exceeds 4 GiB limit",
    _ => "Source length exceeds 2 GiB limit",
};

/// Return value of [`Parser::parse`] and [`Source::parse`], consisting of AST, errors and comments.
///
/// ## AST Validity
///
/// [`program`] will always contain a structurally valid AST, even if there are syntax errors.
/// However, the AST may be semantically invalid. To ensure a valid AST,
/// 1. Check that [`diagnostics`] is empty
/// 2. Run semantic analysis with [syntax error checking
///    enabled](https://docs.rs/oxc_semantic/latest/oxc_semantic/struct.SemanticBuilder.html#method.with_check_syntax_error)
///
/// ## Errors
///
/// Oxc's [`Parser`] is able to recover from some syntax errors and continue parsing.
/// When this happens:
///
/// 1. [`diagnostics`] will be non-empty
/// 2. [`program`] will contain a full AST
/// 3. [`fatal_error`] will be false
///
/// When the parser cannot recover, it will abort and terminate parsing early.
/// [`program`] will be empty and [`fatal_error`] will be `true`.
///
/// [`program`]: ParserReturn::program
/// [`diagnostics`]: ParserReturn::diagnostics
/// [`fatal_error`]: ParserReturn::fatal_error
#[non_exhaustive]
pub struct ParserReturn<'a> {
    /// The parsed AST.
    ///
    /// Will be empty (e.g. no statements, directives, etc) if the parser encountered a fatal error.
    ///
    /// Every node has a unique node ID within this AST. Program has ID zero;
    /// other IDs follow construction order and may have gaps from discarded nodes.
    /// [`Program::next_node_id`] is set past the highest ID allocated during parsing.
    /// Semantic analysis replaces these with its own dense node IDs.
    ///
    /// Every comment in [`Program::comments`] is assigned an owning node in this AST, with a
    /// [`CommentPlacement`](oxc_ast::CommentPlacement) relative to it. Within the deepest node
    /// containing it, a comment trails the child before it if it is at the end of that child's
    /// line, and otherwise leads the child after it. If only one of those children is adjacent,
    /// it is assigned to that one, and if neither is, it is dangling in that node. Annotation
    /// comments lead the call or function they apply to. Comments are dangling in Program after a
    /// fatal error.
    ///
    /// ## Validity
    /// It is possible for the AST to be present and semantically invalid. This will happen if
    /// 1. The [`Parser`] encounters a recoverable syntax error
    /// 2. The logic for checking the violation is in the semantic analyzer
    ///
    /// To ensure a valid AST, check that [`diagnostics`](ParserReturn::diagnostics) is empty. Then, run
    /// semantic analysis with syntax error checking enabled.
    pub program: Program<'a>,

    /// The [module record](https://tc39.es/ecma262/#sec-abstract-module-records) when
    /// [`ParseOptions::build_module_record`] is enabled, even for files without module syntax.
    /// Defaults to `None`.
    pub module_record: Option<ModuleRecord<'a>>,

    /// Syntax errors encountered while parsing.
    ///
    /// This list is not comprehensive. Oxc offloads more-expensive checks to [semantic
    /// analysis](https://docs.rs/oxc_semantic), which can be enabled using
    /// [`SemanticBuilder::with_check_syntax_error`](https://docs.rs/oxc_semantic/latest/oxc_semantic/struct.SemanticBuilder.html#method.with_check_syntax_error).
    pub diagnostics: Diagnostics,

    /// Irregular whitespaces for `Oxlint`
    pub irregular_whitespaces: Box<[Span]>,

    /// Lexed tokens in source order.
    ///
    /// Tokens are only collected when tokens are enabled in [`ParserConfig`].
    pub tokens: ArenaVec<'a, Token>,

    /// Whether the parser encountered a fatal error and terminated early.
    ///
    /// If `false`, either parsing was successful, or parsing was able to recover from a syntax error.
    /// [`diagnostics`] may still contain errors, indicating that the program is not syntactically valid,
    /// but parser was able to recover enough to produce an AST.
    ///
    /// If `true`, parser was unable to parse the source.
    /// [`program`] will be empty and [`diagnostics`] will contain at least one error.
    ///
    /// [`program`]: ParserReturn::program
    /// [`diagnostics`]: ParserReturn::diagnostics
    pub fatal_error: bool,

    /// Whether the file is [flow](https://flow.org).
    pub is_flow_language: bool,
}

/// Return value of [`Parser::parse_expression_at`]: the expression, where it ends, and the
/// comments and tokens read on the way.
#[non_exhaustive]
pub struct ExpressionReturn<'a> {
    /// The parsed expression.
    pub expression: Expression<'a>,

    /// The byte offset where the expression ends.
    pub end: u32,

    /// Comments in source order, up to the token after the expression.
    ///
    /// The parser reads that token, so a comment between the expression's end and it
    /// (`{a /* c */}`) is included.
    pub comments: ArenaVec<'a, Comment>,

    /// The expression's tokens in source order.
    ///
    /// Tokens are only collected when tokens are enabled in [`ParserConfig`].
    /// The token after the expression is not included.
    pub tokens: ArenaVec<'a, Token>,

    /// The token after the expression, which the parser read to find its end, when tokens are
    /// collected and the source text goes on.
    pub next_token: Option<Token>,

    /// Recoverable syntax errors, such as a TypeScript grammar rule the expression breaks.
    /// The expression is whole; a host decides which of them it reports.
    pub diagnostics: Diagnostics,

    /// The whitespace oxc reads that ECMAScript may not, such as U+0085, up to the token after
    /// the part, as [`ParserReturn::irregular_whitespaces`] lists it for a program. It is the
    /// lexer's own list, moved, so a part returns it without allocating.
    pub irregular_whitespaces: Vec<Span>,
}

/// Return value of [`Parser::parse_statement_at`]: the statement, where it ends, and the
/// comments and tokens read on the way.
#[non_exhaustive]
pub struct StatementReturn<'a> {
    /// The parsed statement.
    pub statement: Statement<'a>,

    /// The byte offset where the statement ends.
    pub end: u32,

    /// Comments in source order, up to the token after the statement.
    pub comments: ArenaVec<'a, Comment>,

    /// The statement's tokens in source order.
    ///
    /// Tokens are only collected when tokens are enabled in [`ParserConfig`].
    /// The token after the statement is not included.
    pub tokens: ArenaVec<'a, Token>,

    /// The token after the statement, which the parser read to find its end, when tokens are
    /// collected and the source text goes on.
    pub next_token: Option<Token>,

    /// Recoverable syntax errors, such as a TypeScript grammar rule the statement breaks.
    /// The statement is whole; a host decides which of them it reports.
    pub diagnostics: Diagnostics,

    /// The whitespace oxc reads that ECMAScript may not, such as U+0085, up to the token after
    /// the part, as [`ParserReturn::irregular_whitespaces`] lists it for a program. It is the
    /// lexer's own list, moved, so a part returns it without allocating.
    pub irregular_whitespaces: Vec<Span>,
}

/// The error of [`Parser::parse_expression_at`] or [`Parser::parse_statement_at`]: a syntax error
/// the parser cannot recover from.
#[derive(Debug)]
#[non_exhaustive]
pub struct PartError<'a> {
    /// The errors, the one the parser stopped at last, as [`Parser::parse`] returns them.
    pub diagnostics: Diagnostics,

    /// The tokens read before the parser stopped, the one it stopped at included, when tokens
    /// are enabled in [`ParserConfig`].
    pub tokens: ArenaVec<'a, Token>,

    /// The comments read before the parser stopped, up to the token it stopped at.
    pub comments: ArenaVec<'a, Comment>,

    /// The whitespace oxc reads that ECMAScript may not, such as U+0085, up to the token after
    /// the part, as [`ParserReturn::irregular_whitespaces`] lists it for a program. It is the
    /// lexer's own list, moved, so a part returns it without allocating.
    pub irregular_whitespaces: Vec<Span>,
}

/// What [`ParserImpl::parse_part`] reads.
#[derive(Clone, Copy)]
enum Entry {
    /// An expression; with `whole`, it must reach the end of the source text.
    Expression {
        whole: bool,
    },
    Statement,
    /// A parameter list, or with `types` a type parameter list.
    ArrowHead {
        types: bool,
    },
    /// A binding pattern and its type annotation.
    BindingPattern,
}

/// The node [`ParserImpl::parse_part`] read.
enum Part<'a> {
    Expression(Expression<'a>),
    Statement(Statement<'a>),
}

/// Return value of [`ParserImpl::parse_part`].
struct PartReturn<'a> {
    part: Part<'a>,
    end: u32,
    comments: ArenaVec<'a, Comment>,
    tokens: ArenaVec<'a, Token>,
    next_token: Option<Token>,
    diagnostics: Diagnostics,
    irregular_whitespaces: Vec<Span>,
}

impl<'a> PartReturn<'a> {
    fn into_expression(self) -> ExpressionReturn<'a> {
        let Part::Expression(expression) = self.part else { unreachable!("read an expression") };
        ExpressionReturn {
            expression,
            end: self.end,
            comments: self.comments,
            tokens: self.tokens,
            next_token: self.next_token,
            diagnostics: self.diagnostics,
            irregular_whitespaces: self.irregular_whitespaces,
        }
    }

    /// The expression of a parse that rejects the errors it recovers from.
    fn into_whole_expression(self) -> Result<Expression<'a>, Diagnostics> {
        if !self.diagnostics.is_empty() {
            return Err(self.diagnostics);
        }
        Ok(self.into_expression().expression)
    }

    fn into_statement(self) -> StatementReturn<'a> {
        let Part::Statement(statement) = self.part else { unreachable!("read a statement") };
        StatementReturn {
            statement,
            end: self.end,
            comments: self.comments,
            tokens: self.tokens,
            next_token: self.next_token,
            diagnostics: self.diagnostics,
            irregular_whitespaces: self.irregular_whitespaces,
        }
    }
}

// `ParserReturn` is the output of `ParserImpl::parse`.
// It's created inside a closure, with the closure's `'brand` lifetime.
// `BrandScope::extend_lifetime` changes that lifetime to the lifetime of the allocator
// and source text.
// That's only allowed for types which implement `Unbranded`.
//
// SAFETY: `ParserReturn` meets `Unbranded`'s contract.
// - It doesn't name `BrandOrigin` or `Brand`, or any type which does. In this crate,
//   those types are `LexerSource` and `SourcePosition`, and the types which contain them
//   (`Lexer`, `LexerCheckpoint`, `ParserCheckpoint`, `ParserState`, `ParserImpl`).
// - It doesn't contain a `dyn Trait + 'a`.
// - Its lifetime is the lifetime of the arena. Nothing uses it as a brand.
unsafe impl Unbranded for ParserReturn<'_> {
    type WithLifetime<'a> = ParserReturn<'a>;
}

/// Parse options
///
/// You may provide options using [`Source::parse_with_options`].
#[derive(Debug, Clone, Copy)]
pub struct ParseOptions {
    /// Whether to parse regular expressions or not.
    ///
    /// Default: `false`
    #[cfg(feature = "regular_expression")]
    pub parse_regular_expression: bool,

    /// Allow [`return`] statements outside of functions.
    ///
    /// By default, a return statement at the top level raises an error (`false`).
    ///
    /// Default: `false`
    ///
    /// [`return`]: oxc_ast::ast::ReturnStatement
    pub allow_return_outside_function: bool,

    /// Emit [`ParenthesizedExpression`]s and [`TSParenthesizedType`] in AST.
    ///
    /// If this option is `true`, parenthesized expressions are represented by
    /// (non-standard) [`ParenthesizedExpression`] and [`TSParenthesizedType`] nodes
    /// that have a single `expression` property containing the expression inside parentheses.
    ///
    /// Default: `true`
    ///
    /// [`ParenthesizedExpression`]: oxc_ast::ast::ParenthesizedExpression
    /// [`TSParenthesizedType`]: oxc_ast::ast::TSParenthesizedType
    pub preserve_parens: bool,

    /// Allow V8 runtime calls in the AST.
    /// See: [V8's Parser::ParseV8Intrinsic](https://chromium.googlesource.com/v8/v8/+/35a14c75e397302655d7b3fbe648f9490ae84b7d/src/parsing/parser.cc#4811).
    ///
    /// Default: `false`
    ///
    /// [`V8IntrinsicExpression`]: oxc_ast::ast::V8IntrinsicExpression
    pub allow_v8_intrinsics: bool,

    /// Precompute hashes for identifier names (`Ident`s) in the AST.
    ///
    /// Precomputed hashes speed up `Ident`-keyed hash map operations in semantic analysis
    /// and later compilation stages, at a small cost to parsing speed.
    ///
    /// Only disable this for parse-only pipelines that never rely on `Ident` hashing, such as
    /// parse + serialize or formatting. Unhashed `Ident`s do not compare equal to hashed ones,
    /// so semantic analysis and anything else relying on `Ident` hashing must not run on an AST
    /// parsed with this option disabled.
    ///
    /// Default: `true`
    pub enable_ident_hashes: bool,

    /// Build import/export metadata in [`ParserReturn::module_record`].
    ///
    /// When disabled, [`ParserReturn::module_record`] is `None`. Module detection and
    /// syntax errors, including duplicate exports, are independent of this option.
    ///
    /// Default: `false`
    pub build_module_record: bool,

    /// Lex U+0085 (NEXT LINE) and U+200B (ZERO WIDTH SPACE) as whitespace and list them with the
    /// irregular whitespace, instead of reporting them as invalid characters. ECMAScript has
    /// neither as whitespace, so this is for a host whose own parser decides what they mean.
    ///
    /// Default: `false`
    pub whitespace_beyond_ecmascript: bool,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            #[cfg(feature = "regular_expression")]
            parse_regular_expression: false,
            allow_return_outside_function: false,
            preserve_parens: true,
            allow_v8_intrinsics: false,
            enable_ident_hashes: true,
            build_module_record: false,
            whitespace_beyond_ecmascript: false,
        }
    }
}

/// Recursive Descent Parser for ECMAScript and TypeScript
///
/// See [`Parser::parse`] for entry function.
pub struct Parser<'a, C: ParserConfig = NoTokensParserConfig> {
    allocator: &'a Allocator,
    source_text: &'a str,
    source_type: SourceType,
    options: ParseOptions,
    config: C,
    start: u32,
}

impl<'a> Parser<'a> {
    /// Create a new [`Parser`]
    ///
    /// `source_text` is parsed in place. It is not copied into `allocator`.
    /// [`Program::source_text`] and strings in the AST refer to `source_text` itself.
    ///
    /// # Parameters
    /// - `allocator`: [Memory arena](oxc_allocator::Allocator) for allocating AST nodes
    /// - `source_text`: Source code to parse
    /// - `source_type`: Source type (e.g. JavaScript, TypeScript, JSX, ESM Module, Script)
    pub fn new(allocator: &'a Allocator, source_text: &'a str, source_type: SourceType) -> Self {
        let options = ParseOptions::default();
        Self {
            allocator,
            source_text,
            source_type,
            options,
            config: NoTokensParserConfig,
            start: 0,
        }
    }
}

impl<'a, C: ParserConfig> Parser<'a, C> {
    /// Set parse options
    #[must_use]
    pub fn with_options(mut self, options: ParseOptions) -> Self {
        self.options = options;
        self
    }

    /// Set parser config.
    ///
    /// See [`ParserConfig`] for more details.
    #[must_use]
    pub fn with_config<Config: ParserConfig>(self, config: Config) -> Parser<'a, Config> {
        Parser {
            allocator: self.allocator,
            source_text: self.source_text,
            source_type: self.source_type,
            options: self.options,
            config,
            start: self.start,
        }
    }

    /// Start parsing at byte offset `start` of the source text.
    ///
    /// [`Parser::parse`] then reads `source_text[start..]` as the program, and spans are offsets
    /// into the whole source text. A language that embeds scripts (such as a `<script>` element)
    /// can pass the text up to the end of the script and parse it in place.
    ///
    /// # Panics
    /// When parsing, if `start` is past the end of the source text or not on a character
    /// boundary.
    #[must_use]
    pub fn with_start(mut self, start: u32) -> Self {
        self.start = start;
        self
    }

    /// Main entry point
    ///
    /// Returns an empty `Program` on unrecoverable error,
    /// Recoverable errors are stored inside `errors`.
    ///
    /// See the [module-level documentation](crate) for examples and more information.
    #[inline]
    pub fn parse(self) -> ParserReturn<'a> {
        let Self { allocator, source_text, source_type, options, config, start } = self;
        match ValidSource::from_str(source_text, source_type, allocator) {
            Ok(source) => Source::parse_valid_source(source, options, config, start),
            Err(error) => {
                invalid_parser_return(error, source_type, allocator, options.build_module_record)
            }
        }
    }

    /// Parse a single [`Expression`].
    ///
    /// Every node receives a unique, nonzero node ID. IDs follow construction
    /// order and may have gaps from discarded nodes.
    ///
    /// # Example
    ///
    /// ```rust
    /// use oxc_allocator::Allocator;
    /// use oxc_ast::ast::Expression;
    /// use oxc_parser::Parser;
    /// use oxc_span::SourceType;
    ///
    /// let src = "1 + 2";
    /// let allocator = Allocator::new();
    /// let source_type = SourceType::default();
    ///
    /// let expr: Expression<'_> = Parser::new(&allocator, src, source_type).parse_expression().unwrap();
    /// ```
    ///
    /// # Errors
    /// If the source code being parsed has syntax errors.
    #[inline]
    pub fn parse_expression(self) -> Result<Expression<'a>, Diagnostics> {
        let start = self.start;
        self.parse_part_from(start, Entry::Expression { whole: true })
            .map_err(|error| error.diagnostics)
            .and_then(PartReturn::into_whole_expression)
    }

    /// Parse a single [`Expression`] that starts at byte offset `start` of the source text,
    /// and stop where it ends, like acorn's `parseExpressionAt`.
    ///
    /// Returns the expression, the byte offset where it ends, and its comments and tokens.
    /// The text after the expression is not parsed, but the token right after it is read.
    /// Spans are offsets into the whole source text, so a language that embeds expressions
    /// (such as a template) can parse each one in place.
    ///
    /// # Example
    ///
    /// ```rust
    /// use oxc_allocator::Allocator;
    /// use oxc_parser::Parser;
    /// use oxc_span::{GetSpan, SourceType};
    ///
    /// let src = "<p>{a + b /* sum */}</p>";
    /// let allocator = Allocator::new();
    /// let ret =
    ///     Parser::new(&allocator, src, SourceType::default()).parse_expression_at(4).unwrap();
    /// assert_eq!((ret.expression.span().start, ret.expression.span().end, ret.end), (4, 9, 9));
    /// assert_eq!(ret.comments[0].span.start, 10);
    /// ```
    ///
    /// # Errors
    /// If the expression has a syntax error the parser cannot recover from. The errors it
    /// recovers from are in the returned `diagnostics`, as [`Parser::parse`] returns them.
    ///
    /// # Panics
    /// If `start` is past the end of the source text or not on a character boundary.
    pub fn parse_expression_at(self, start: u32) -> Result<ExpressionReturn<'a>, PartError<'a>> {
        self.parse_part_from(start, Entry::Expression { whole: false })
            .map(PartReturn::into_expression)
    }

    /// Parse the parameter list that starts with the `(` at byte offset `start` of the source
    /// text, and stop after its `)`, as svelte reads a snippet's parameters with acorn.
    ///
    /// The list is returned as the head of an arrow function without a body, as acorn's
    /// `parseFunctionParams` fills one: an [`Expression::ArrowFunctionExpression`] whose `params`
    /// are the list, whose span is from the `(` to the `)`, and whose body is empty.
    ///
    /// # Example
    ///
    /// ```rust
    /// use oxc_allocator::Allocator;
    /// use oxc_parser::Parser;
    /// use oxc_span::SourceType;
    ///
    /// let src = "{#snippet row(a = ')')}";
    /// let allocator = Allocator::new();
    /// let ret =
    ///     Parser::new(&allocator, src, SourceType::default()).parse_parameters_at(13).unwrap();
    /// assert_eq!(ret.end, 22);
    /// ```
    ///
    /// # Errors
    /// As [`Parser::parse_expression_at`].
    ///
    /// # Panics
    /// If `start` is past the end of the source text or not on a character boundary.
    pub fn parse_parameters_at(self, start: u32) -> Result<ExpressionReturn<'a>, PartError<'a>> {
        self.parse_part_from(start, Entry::ArrowHead { types: false })
            .map(PartReturn::into_expression)
    }

    /// Parse the TypeScript type parameter list that starts with the `<` at byte offset `start`
    /// of the source text, and stop after its `>`, as svelte reads a snippet's.
    ///
    /// The list is returned as [`Parser::parse_parameters_at`] returns one, in the arrow
    /// function's `type_parameters`, with no parameters.
    ///
    /// # Errors
    /// As [`Parser::parse_expression_at`], and where the source type is not TypeScript or no
    /// `<` is at `start`.
    ///
    /// # Panics
    /// If `start` is past the end of the source text or not on a character boundary.
    pub fn parse_type_parameters_at(
        self,
        start: u32,
    ) -> Result<ExpressionReturn<'a>, PartError<'a>> {
        self.parse_part_from(start, Entry::ArrowHead { types: true })
            .map(PartReturn::into_expression)
    }

    /// Parse the binding pattern that starts at byte offset `start` of the source text, with its
    /// type annotation in TypeScript, and stop where it ends, as acorn's `parseBindingAtom` does
    /// from a position. A default value after the pattern is not read.
    ///
    /// The pattern is returned as [`Parser::parse_parameters_at`] returns a list, as the one
    /// parameter of the arrow function.
    ///
    /// # Example
    ///
    /// ```rust
    /// use oxc_allocator::Allocator;
    /// use oxc_parser::Parser;
    /// use oxc_span::SourceType;
    ///
    /// let src = "{#each a as { b = /}/ }, i}";
    /// let allocator = Allocator::new();
    /// let ret =
    ///     Parser::new(&allocator, src, SourceType::default()).parse_binding_pattern_at(12).unwrap();
    /// assert_eq!(ret.end, 23);
    /// ```
    ///
    /// # Errors
    /// As [`Parser::parse_expression_at`].
    ///
    /// # Panics
    /// If `start` is past the end of the source text or not on a character boundary.
    pub fn parse_binding_pattern_at(
        self,
        start: u32,
    ) -> Result<ExpressionReturn<'a>, PartError<'a>> {
        self.parse_part_from(start, Entry::BindingPattern).map(PartReturn::into_expression)
    }

    /// Parse a single [`Statement`] that starts at byte offset `start` of the source text,
    /// and stop where it ends, as acorn's `parseStatement` does from a position.
    ///
    /// Returns the statement, the byte offset where it ends, and its comments and tokens.
    /// A `}` after the statement ends it as a `;` would, so a template can embed a
    /// declaration such as `{let a = 1}`.
    ///
    /// # Example
    ///
    /// ```rust
    /// use oxc_allocator::Allocator;
    /// use oxc_parser::Parser;
    /// use oxc_span::{GetSpan, SourceType};
    ///
    /// let src = "<p>{let a = 1, b = 2}</p>";
    /// let allocator = Allocator::new();
    /// let ret =
    ///     Parser::new(&allocator, src, SourceType::default()).parse_statement_at(4).unwrap();
    /// assert_eq!((ret.statement.span().start, ret.end), (4, 20));
    /// ```
    ///
    /// # Errors
    /// If the statement has a syntax error the parser cannot recover from. The errors it
    /// recovers from are in the returned `diagnostics`, as [`Parser::parse`] returns them.
    ///
    /// # Panics
    /// If `start` is past the end of the source text or not on a character boundary.
    pub fn parse_statement_at(self, start: u32) -> Result<StatementReturn<'a>, PartError<'a>> {
        self.parse_part_from(start, Entry::Statement).map(PartReturn::into_statement)
    }

    fn parse_part_from(self, start: u32, entry: Entry) -> Result<PartReturn<'a>, PartError<'a>> {
        let source = ValidSource::from_str(self.source_text, self.source_type, self.allocator)
            .map_err(|error| PartError {
                diagnostics: error.into_diagnostic().into(),
                tokens: ArenaVec::new_in(&self.allocator),
                comments: ArenaVec::new_in(&self.allocator),
                irregular_whitespaces: Vec::new(),
            })?;
        Source::parse_part_valid_source(source, self.options, self.config, start, entry)
    }
}

impl<'a> Source<'a> {
    /// Parse this [`Source`], with default [`ParseOptions`].
    ///
    /// Returns an empty `Program` on unrecoverable error.
    /// Recoverable errors are stored inside [`ParserReturn::diagnostics`].
    ///
    /// # Example
    ///
    /// ```
    /// use oxc_allocator::Allocator;
    /// use oxc_parser::Source;
    /// use oxc_span::SourceType;
    ///
    /// let allocator = Allocator::default();
    /// let source = Source::from_str("let x = 1;", SourceType::mjs(), &allocator);
    /// let ret = source.parse();
    /// assert!(ret.diagnostics.is_empty());
    /// assert_eq!(ret.program.body.len(), 1);
    /// ```
    pub fn parse(self) -> ParserReturn<'a> {
        self.parse_with_options(ParseOptions::default())
    }

    /// Parse this [`Source`], with the provided [`ParseOptions`].
    ///
    /// Returns an empty `Program` on unrecoverable error.
    /// Recoverable errors are stored inside [`ParserReturn::diagnostics`].
    pub fn parse_with_options(self, options: ParseOptions) -> ParserReturn<'a> {
        self.parse_with_config(options, NoTokensParserConfig)
    }

    /// Parse this [`Source`], with the provided [`ParseOptions`] and [`ParserConfig`].
    ///
    /// Returns an empty `Program` on unrecoverable error.
    /// Recoverable errors are stored inside [`ParserReturn::diagnostics`].
    ///
    /// See [`ParserConfig`] for more details.
    #[inline]
    pub fn parse_with_config<C: ParserConfig>(
        self,
        options: ParseOptions,
        config: C,
    ) -> ParserReturn<'a> {
        let allocator = self.allocator();
        let source_type = self.source_type();
        match ValidSource::new(self) {
            Ok(source) => Self::parse_valid_source(source, options, config, 0),
            Err(error) => {
                invalid_parser_return(error, source_type, allocator, options.build_module_record)
            }
        }
    }

    /// Parse a [`ValidSource`], with the provided [`ParseOptions`] and [`ParserConfig`].
    ///
    /// [`Source::parse_with_config`] and [`Parser::parse`] both call this.
    //
    // # Implementation note
    //
    // The parser is generic over `C: ParserConfig`. Rust monomorphizes generic functions
    // per consuming crate (the legacy mangled name encodes the instantiating crate's
    // disambiguator, and `share-generics` is off at `opt-level >= 2`).
    // For a parser that's pulled in by ~15 crates in a real workspace, that means ~15 private
    // copies of every parser method in the final cdylib. None of them can be deduped by COMDAT
    // (different names) or fat LTO (slightly different inlining contexts).
    //
    // To avoid that, this method and `parse_part_valid_source` dispatch via `Any`
    // to a non-generic helper for each of the 3 known configs.
    //
    // - Each helper is non-generic, so it's emitted exactly once in `oxc_parser`'s rlib,
    //   and shared by all consumers.
    // - The helpers are `#[inline(never)]`, to prevent fat LTO from re-inlining the parser body
    //   across the rlib boundary, which would defeat the purpose.
    // - The `Any::is` / `downcast_ref` checks const-fold when `C` is concrete. The trait object
    //   is built from a known concrete type at every monomorphization site, so LLVM devirtualises
    //   the vtable call to `Any::type_id`, and folds the comparison. That leaves
    //   each monomorphization of the dispatch as a single call into the matching helper.
    // - A user-defined `ParserConfig` (rare) falls through to a generic body, which is
    //   monomorphized per consuming crate. That's the same cost the parser had without
    //   this pattern. It's just contained to the rare custom-config case.
    #[inline]
    fn parse_valid_source<C: ParserConfig>(
        source: ValidSource<'a>,
        options: ParseOptions,
        config: C,
        start: u32,
    ) -> ParserReturn<'a> {
        let config_any: &dyn Any = &config;
        if config_any.is::<NoTokensParserConfig>() {
            #[inline(never)]
            fn parse(
                source: ValidSource<'_>,
                options: ParseOptions,
                start: u32,
            ) -> ParserReturn<'_> {
                ParserImpl::parse(source, options, NoTokensParserConfig, start)
            }
            parse(source, options, start)
        } else if config_any.is::<TokensParserConfig>() {
            #[inline(never)]
            fn parse(
                source: ValidSource<'_>,
                options: ParseOptions,
                start: u32,
            ) -> ParserReturn<'_> {
                ParserImpl::parse(source, options, TokensParserConfig, start)
            }
            parse(source, options, start)
        } else if let Some(&config) = config_any.downcast_ref::<RuntimeParserConfig>() {
            #[inline(never)]
            fn parse(
                source: ValidSource<'_>,
                options: ParseOptions,
                config: RuntimeParserConfig,
                start: u32,
            ) -> ParserReturn<'_> {
                ParserImpl::parse(source, options, config, start)
            }
            parse(source, options, config, start)
        } else {
            // User-defined `ParserConfig`. Generic codegen here, monomorphized per consuming crate.
            // Users using custom configs would need to perform the monomorphization themselves.
            ParserImpl::parse(source, options, config, start)
        }
    }

    /// Parse a section of this [`Source`], with default [`ParseOptions`].
    ///
    /// This is for files which contain JS/TS code embedded in something else
    /// (e.g. `.vue`, `.svelte`, `.astro`). The section is parsed in place, without copying it.
    ///
    /// The section is the bytes of the source from offset `start` up to (not including) `end`.
    /// It's parsed as `source_type`. The [`SourceType`] of the [`Source`] itself is not used.
    ///
    /// [`Span`]s in the returned AST are relative to the start of the section,
    /// and [`Program::source_text`] is the text of the section only.
    /// Use [`Source::into_str`] to get the text of the whole source, after parsing its sections.
    /// If a section is the whole source, and it's valid UTF-8, [`Source::into_str`] does not
    /// validate the source again.
    ///
    /// Sections must be parsed in the order they appear in the source, and must not overlap.
    /// The ASTs of sections which have been parsed borrow their source text.
    ///
    /// Returns an empty `Program` on unrecoverable error.
    /// Recoverable errors are stored inside [`ParserReturn::diagnostics`].
    /// It's an unrecoverable error if the section is not valid UTF-8, which includes `start`
    /// or `end` not being on a UTF-8 character boundary. The rest of the source does not need
    /// to be valid UTF-8.
    ///
    /// # Example
    ///
    /// ```
    /// use oxc_allocator::Allocator;
    /// use oxc_parser::Source;
    /// use oxc_span::SourceType;
    ///
    /// let allocator = Allocator::default();
    /// let html = "<script>let x = 1;</script><script>let y = 2;</script>";
    /// let mut source = Source::from_str(html, SourceType::mjs(), &allocator);
    ///
    /// let ret1 = source.parse_section(SourceType::mjs(), 8, 18);
    /// assert_eq!(ret1.program.source_text, "let x = 1;");
    ///
    /// let ret2 = source.parse_section(SourceType::ts(), 35, 45);
    /// assert_eq!(ret2.program.source_text, "let y = 2;");
    ///
    /// assert_eq!(source.into_str().unwrap(), html);
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if any of:
    ///
    /// - `start > end`.
    /// - `end > self.len()`.
    /// - `start` is before the end of a section which was parsed previously.
    ///
    /// [`Span`]: oxc_span::Span
    pub fn parse_section(
        &mut self,
        source_type: SourceType,
        start: usize,
        end: usize,
    ) -> ParserReturn<'a> {
        self.parse_section_with_options(source_type, start, end, ParseOptions::default())
    }

    /// Parse a section of this [`Source`], with the provided [`ParseOptions`].
    ///
    /// See [`Source::parse_section`] for details.
    ///
    /// # Panics
    ///
    /// Panics in the same circumstances as [`Source::parse_section`].
    pub fn parse_section_with_options(
        &mut self,
        source_type: SourceType,
        start: usize,
        end: usize,
        options: ParseOptions,
    ) -> ParserReturn<'a> {
        self.parse_section_with_config(source_type, start, end, options, NoTokensParserConfig)
    }

    /// Parse a section of this [`Source`], with the provided [`ParseOptions`]
    /// and [`ParserConfig`].
    ///
    /// See [`Source::parse_section`] and [`ParserConfig`] for details.
    ///
    /// # Panics
    ///
    /// Panics in the same circumstances as [`Source::parse_section`].
    #[inline]
    pub fn parse_section_with_config<C: ParserConfig>(
        &mut self,
        source_type: SourceType,
        start: usize,
        end: usize,
        options: ParseOptions,
        config: C,
    ) -> ParserReturn<'a> {
        // SAFETY: `parse_with_config` consumes the section `Source`. The parser and lexer
        // it creates are dropped before it returns, and `SourcePosition`s cannot outlive them,
        // because they're branded. `ParserReturn` contains only references to the section's
        // source text, and offsets into it.
        let ret = unsafe {
            self.with_section(source_type, start, end, |section| {
                section.parse_with_config(options, config)
            })
        };

        // If the section is the whole source, and the parser found it to be valid UTF-8,
        // record that, so `Source::as_str` and `Source::into_str` do not validate it again
        if start == 0 && ret.program.source_text.len() == self.len() {
            // SAFETY: `Program::source_text` is the text of the section if the parser found
            // the section to be valid UTF-8, and is empty if it did not.
            // The section starts at the start of the source, and `Program::source_text`
            // is as long as the source. So either the section is the whole source,
            // and it's valid UTF-8, or the source is empty, which is also valid UTF-8.
            unsafe { self.set_valid_utf8() };
        }

        ret
    }

    /// Parse this [`Source`] as a single [`Expression`], with default [`ParseOptions`].
    ///
    /// Every node receives a unique, nonzero node ID. IDs follow construction
    /// order and may have gaps from discarded nodes.
    ///
    /// # Example
    ///
    /// ```
    /// use oxc_allocator::Allocator;
    /// use oxc_ast::ast::Expression;
    /// use oxc_parser::Source;
    /// use oxc_span::SourceType;
    ///
    /// let allocator = Allocator::default();
    /// let source = Source::from_str("1 + 2", SourceType::default(), &allocator);
    /// let expr: Expression<'_> = source.parse_expression().unwrap();
    /// ```
    ///
    /// # Errors
    ///
    /// Returns `Err` if the source has syntax errors, or is not valid UTF-8.
    pub fn parse_expression(self) -> Result<Expression<'a>, Diagnostics> {
        self.parse_expression_with_options(ParseOptions::default())
    }

    /// Parse an expression for insertion into an existing [`Program`], allocating
    /// IDs from its `next_node_id` counter. A failed parse leaves the counter unchanged.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the source has syntax errors, or is not valid UTF-8.
    pub fn parse_expression_with_node_ids(
        self,
        next_node_id: NodeIdCounter<'_>,
    ) -> Result<Expression<'a>, Diagnostics> {
        let source = ValidSource::new(self).map_err(ParserDiagnostic::into_diagnostic)?;
        ParserImpl::parse_part(
            source,
            ParseOptions::default(),
            NoTokensParserConfig,
            Some(next_node_id),
            0,
            Entry::Expression { whole: true },
        )
        .map_err(|error| error.diagnostics)
        .and_then(PartReturn::into_whole_expression)
    }

    /// Parse this [`Source`] as a single [`Expression`], with the provided [`ParseOptions`].
    ///
    /// # Errors
    ///
    /// Returns `Err` if the source has syntax errors, or is not valid UTF-8.
    pub fn parse_expression_with_options(
        self,
        options: ParseOptions,
    ) -> Result<Expression<'a>, Diagnostics> {
        self.parse_expression_with_config(options, NoTokensParserConfig)
    }

    /// Parse this [`Source`] as a single [`Expression`], with the provided [`ParseOptions`]
    /// and [`ParserConfig`].
    ///
    /// See [`ParserConfig`] for more details.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the source has syntax errors, or is not valid UTF-8.
    #[inline]
    pub fn parse_expression_with_config<C: ParserConfig>(
        self,
        options: ParseOptions,
        config: C,
    ) -> Result<Expression<'a>, Diagnostics> {
        let source = ValidSource::new(self).map_err(ParserDiagnostic::into_diagnostic)?;
        Self::parse_part_valid_source(source, options, config, 0, Entry::Expression { whole: true })
            .map_err(|error| error.diagnostics)
            .and_then(PartReturn::into_whole_expression)
    }

    /// Parse what `entry` names from byte offset `start` of a [`ValidSource`],
    /// with the provided [`ParseOptions`] and [`ParserConfig`].
    ///
    /// [`Source::parse_expression_with_config`] and [`Parser::parse_expression`] both call this.
    //
    // # Implementation note
    // Dispatches via `Any`, same as `parse_valid_source` does.
    #[inline]
    fn parse_part_valid_source<C: ParserConfig>(
        source: ValidSource<'a>,
        options: ParseOptions,
        config: C,
        start: u32,
        entry: Entry,
    ) -> Result<PartReturn<'a>, PartError<'a>> {
        let config_any: &dyn Any = &config;
        if config_any.is::<NoTokensParserConfig>() {
            #[inline(never)]
            fn parse(
                source: ValidSource<'_>,
                options: ParseOptions,
                start: u32,
                entry: Entry,
            ) -> Result<PartReturn<'_>, PartError<'_>> {
                ParserImpl::parse_part(source, options, NoTokensParserConfig, None, start, entry)
            }
            parse(source, options, start, entry)
        } else if config_any.is::<TokensParserConfig>() {
            #[inline(never)]
            fn parse(
                source: ValidSource<'_>,
                options: ParseOptions,
                start: u32,
                entry: Entry,
            ) -> Result<PartReturn<'_>, PartError<'_>> {
                ParserImpl::parse_part(source, options, TokensParserConfig, None, start, entry)
            }
            parse(source, options, start, entry)
        } else if let Some(&config) = config_any.downcast_ref::<RuntimeParserConfig>() {
            #[inline(never)]
            fn parse(
                source: ValidSource<'_>,
                options: ParseOptions,
                config: RuntimeParserConfig,
                start: u32,
                entry: Entry,
            ) -> Result<PartReturn<'_>, PartError<'_>> {
                ParserImpl::parse_part(source, options, config, None, start, entry)
            }
            parse(source, options, config, start, entry)
        } else {
            ParserImpl::parse_part(source, options, config, None, start, entry)
        }
    }
}

/// Where the first label of `error` starts.
fn first_offset(error: &OxcDiagnostic) -> Option<u32> {
    error.labels.first().map(oxc_span::LabeledSpan::offset)
}

/// The lexer's errors and the parser's, each in the order it raised them, as one list in the order
/// the source is read: an error of the lexer goes before the parser's errors after its token.
fn in_reading_order(
    lexer: impl Iterator<Item = OxcDiagnostic>,
    parser: impl Iterator<Item = OxcDiagnostic>,
) -> impl Iterator<Item = OxcDiagnostic> {
    let (mut lexer, mut parser) = (lexer.peekable(), parser.peekable());
    std::iter::from_fn(move || {
        let parser_first = match (lexer.peek(), parser.peek()) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(lexed), Some(parsed)) => {
                first_offset(parsed).zip(first_offset(lexed)).is_some_and(|(p, l)| p < l)
            }
        };
        if parser_first { parser.next() } else { lexer.next() }
    })
}

/// Implementation of parser.
/// `Parser` is just a public wrapper, the guts of the implementation is in this type.
#[repr(C)]
struct ParserImpl<'a, C: ParserConfig> {
    /// The current parsing token
    token: Token,

    /// The end range of the previous token
    prev_token_end: u32,

    /// Options
    options: ParseOptions,

    pub(crate) lexer: Lexer<'a, C::LexerConfig>,

    /// SourceType: JavaScript or TypeScript, Script or Module, jsx support?
    source_type: SourceType,

    /// Source Code
    source_text: &'a str,

    /// All syntax errors from parser and lexer
    /// Note: favor adding to `Diagnostics` instead of raising Err
    ///
    /// Stored in deferred (unmaterialized) form and materialized once at parse exit.
    errors: Vec<ParserDiagnostic<'a>>,

    /// Errors that are only valid if the file is determined to be a Script (not a Module).
    /// For `ModuleKind::Unambiguous`, we defer ESM-only errors (like top-level await)
    /// until we know whether the file is ESM or Script.
    /// If resolved to Module → discard these errors.
    /// If resolved to Script → emit these errors.
    deferred_script_errors: Vec<ParserDiagnostic<'a>>,

    fatal_error: Option<FatalError<'a>>,

    comment_attacher: CommentAttacher,

    /// Parser state
    state: ParserState<'a>,

    /// Parsing context
    ctx: Context,

    /// Ast builder for creating AST nodes
    ast: ParserAstBuilder<'a>,

    /// Module Record Builder
    module_record_builder: ModuleRecordBuilder<'a>,

    /// Precomputed typescript detection
    is_ts: bool,
}

impl<'a, C: ParserConfig> ParserImpl<'a, C> {
    /// Create a new [`ParserImpl`].
    ///
    /// `brand_origin` is for the `LexerSource` in the `ParserImpl`'s [`Lexer`] (see [`brands`]).
    ///
    /// [`brands`]: oxc_data_structures::brands
    #[inline]
    #[expect(clippy::needless_pass_by_value)]
    fn new(
        source: ValidSource<'a>,
        options: ParseOptions,
        config: C,
        brand_origin: BrandOrigin<'a>,
    ) -> Self {
        let allocator = source.allocator();
        let source_text = source.source_text();
        let source_type = source.source_type();

        let mut lexer = Lexer::new(&source, config.lexer_config(), brand_origin);
        lexer.whitespace_beyond_ecmascript = options.whitespace_beyond_ecmascript;
        Self {
            options,
            lexer,
            source_type,
            source_text,
            errors: vec![],
            deferred_script_errors: vec![],
            fatal_error: None,
            token: Token::default(),
            prev_token_end: 0,
            comment_attacher: CommentAttacher::default(),
            state: ParserState::new(allocator),
            ctx: Self::default_context(source_type, options),
            ast: ParserAstBuilder::new(allocator),
            module_record_builder: ModuleRecordBuilder::new(
                allocator,
                source_type,
                options.build_module_record,
            ),
            is_ts: source_type.is_typescript(),
        }
    }

    /// Main entry point
    ///
    /// Returns an empty `Program` on unrecoverable error,
    /// Recoverable errors are stored inside `errors`.
    fn parse(
        source: ValidSource<'a>,
        options: ParseOptions,
        config: C,
        start: u32,
    ) -> ParserReturn<'a> {
        #[cfg(debug_assertions)]
        let source_region = check_pointers::SourceRegion::new(&source);

        // The `ParserImpl` is created inside the closure, with the closure's lifetime `'brand`.
        // The closure must accept any `'brand`, so code in it can't treat `'brand` as the same
        // as any other lifetime. That makes `'brand` a brand (see `oxc_data_structures::brands`).
        //
        // `parse_impl` creates the `ParserImpl` and consumes it, all within this one closure.
        // Passing it by value into a 2nd closure would copy the whole `ParserImpl`, which is large.
        let ret = BrandOrigin::scope_within(|brand_origin, brand_scope: BrandScope<'_, 'a>| {
            // `source` is shortened from `'a` to `'brand` here
            let ret = ParserImpl::parse_impl(source, options, config, brand_origin, start);

            // Change lifetime of the output from `'brand` back to `'a`
            brand_scope.extend_lifetime::<ParserReturn>(ret)
        });

        // Check every pointer in the output points into the arena or the source text
        #[cfg(debug_assertions)]
        source_region.check_parser_return(&ret);

        ret
    }

    /// Parse `source` as a program.
    ///
    /// `brand_origin` is for the `LexerSource` in the `ParserImpl`'s [`Lexer`] (see [`brands`]).
    ///
    /// [`brands`]: oxc_data_structures::brands
    #[inline]
    fn parse_impl(
        source: ValidSource<'a>,
        options: ParseOptions,
        config: C,
        brand_origin: BrandOrigin<'a>,
        start: u32,
    ) -> ParserReturn<'a> {
        let mut parser = Self::new(source, options, config, brand_origin);

        let mut program = parser.parse_program(start);
        let mut has_fatal_error = false;

        if let Some(fatal_error) = parser.fatal_error.take() {
            has_fatal_error = true;
            parser.errors.truncate(fatal_error.errors_len);
            if !parser.lexer.errors.is_empty() && parser.cur_kind().is_eof() {
                // Noop
            } else {
                parser.error(fatal_error.error);
            }

            program = Program::dummy(parser.allocator());
            program.source_type = parser.source_type;
            program.source_text = parser.source_text;
        }

        if !has_fatal_error {
            parser
                .errors
                .retain(|error| !matches!(error, ParserDiagnostic::strict_reserved_word { .. }));
        }

        parser.check_unfinished_errors();

        if has_fatal_error {
            comment_attachment::attach_comments_to_program(
                &mut parser.lexer.trivia_builder.comments,
            );
        } else {
            parser.attach_remaining_comments(&program);
        }

        let mut is_flow_language = false;
        let mut errors = Diagnostics::new();
        // only check for `@flow` if the file failed to parse.
        if (!parser.lexer.errors.is_empty() || !parser.errors.is_empty())
            && let Some(error) = parser.flow_error()
        {
            is_flow_language = true;
            errors.push(error.into_diagnostic());
        }
        let has_module_syntax = parser.module_record_builder.has_module_syntax();
        let (module_record, mut module_record_errors) = parser.module_record_builder.build();
        if errors.len() != 1 {
            errors.reserve(
                parser.lexer.errors.len() + parser.errors.len() + module_record_errors.len(),
            );
            let lexer = parser.lexer.errors.drain(..).map(ParserDiagnostic::into_diagnostic);
            let parsed = parser.errors.drain(..).map(ParserDiagnostic::into_diagnostic);
            errors.extend(in_reading_order(lexer, parsed));
            errors.append(&mut module_record_errors);
        }
        let irregular_whitespaces =
            std::mem::take(&mut parser.lexer.trivia_builder.irregular_whitespaces)
                .into_boxed_slice();

        let source_type = program.source_type;
        if source_type.is_unambiguous() {
            if has_module_syntax {
                // Resolved to Module - discard deferred script errors (TLA is valid in ESM)
                // but emit deferred module errors (HTML comments are invalid in ESM)
                program.source_type = source_type.with_module(true);
                errors.extend(
                    parser
                        .lexer
                        .deferred_module_errors
                        .drain(..)
                        .map(ParserDiagnostic::into_diagnostic),
                );
            } else {
                // Resolved to Script - emit deferred script errors
                // discard deferred module errors (HTML comments are valid in scripts)
                program.source_type = source_type.with_script(true);
                errors.extend(
                    parser
                        .deferred_script_errors
                        .into_iter()
                        .map(ParserDiagnostic::into_diagnostic),
                );
            }
        }

        let tokens = if has_fatal_error {
            // The tokens read before the error, which locate it.
            let mut tokens = parser.lexer.take_tokens();
            while tokens
                .last()
                .is_some_and(|token| matches!(token.kind(), Kind::Eof | Kind::Undetermined))
            {
                tokens.pop();
            }
            tokens
        } else {
            parser.lexer.finalize_tokens()
        };

        program.comments = parser.lexer.trivia_builder.comments.take_vec(&parser.ast);

        ParserReturn {
            program,
            module_record,
            diagnostics: errors,
            irregular_whitespaces,
            tokens,
            fatal_error: has_fatal_error,
            is_flow_language,
        }
    }

    fn parse_part(
        source: ValidSource<'a>,
        options: ParseOptions,
        config: C,
        next_node_id: Option<NodeIdCounter<'_>>,
        start: u32,
        entry: Entry,
    ) -> Result<PartReturn<'a>, PartError<'a>> {
        /// Wrapper around `Result<PartReturn<'a>, PartError<'a>>`.
        /// `Result<T, E>` is only [`Unbranded`] if `T` and `E` are. `Diagnostics` is from another
        /// crate, so this crate can't implement `Unbranded` for it.
        struct PartParserReturn<'a>(Result<PartReturn<'a>, PartError<'a>>);

        // SAFETY: `PartParserReturn` meets `Unbranded`'s contract.
        // `Expression`, `Statement`, `Comment`, `Token` and `Diagnostics` don't name `BrandOrigin`
        // or `Brand`, or any type which does, and they don't contain a `dyn Trait + 'a`.
        // Their lifetime is the lifetime of the arena. Nothing uses it as a brand.
        unsafe impl Unbranded for PartParserReturn<'_> {
            type WithLifetime<'a> = PartParserReturn<'a>;
        }

        #[cfg(debug_assertions)]
        let source_region = check_pointers::SourceRegion::new(&source);

        // See comments in `parse`
        let ret = BrandOrigin::scope_within(|brand_origin, brand_scope: BrandScope<'_, 'a>| {
            let ret = ParserImpl::parse_part_impl(
                source,
                options,
                config,
                brand_origin,
                next_node_id,
                start,
                entry,
            );

            // Change lifetime of the output from `'brand` back to `'a`
            brand_scope.extend_lifetime::<PartParserReturn>(PartParserReturn(ret)).0
        });

        // Check every pointer in the output points into the arena or the source text
        #[cfg(debug_assertions)]
        if let Ok(PartReturn { part: Part::Expression(expression), .. }) = &ret {
            source_region.check_expression(expression);
        }

        ret
    }

    /// Parse what `entry` names in `source`, from byte offset `start`.
    ///
    /// `brand_origin` is for the `LexerSource` in the `ParserImpl`'s [`Lexer`] (see [`brands`]).
    ///
    /// [`brands`]: oxc_data_structures::brands
    fn parse_part_impl(
        source: ValidSource<'a>,
        options: ParseOptions,
        config: C,
        brand_origin: BrandOrigin<'a>,
        next_node_id: Option<NodeIdCounter<'_>>,
        start: u32,
        entry: Entry,
    ) -> Result<PartReturn<'a>, PartError<'a>> {
        let mut parser = Self::new(source, options, config, brand_origin);
        if let Some(counter) = next_node_id {
            parser.ast.next_node_id.set(counter.get());
        }
        if start != 0 {
            parser.lexer.set_offset(start);
        }

        // Initialize by moving onto the first token
        parser.token = parser.lexer.first_token_without_hashbang();
        let part = match entry {
            Entry::Expression { .. } => Part::Expression(parser.parse_expr()),
            Entry::ArrowHead { types } => Part::Expression(parser.parse_arrow_head_part(types)),
            Entry::BindingPattern => Part::Expression(parser.parse_binding_pattern_part()),
            Entry::Statement => {
                Part::Statement(parser.parse_statement_list_item(StatementContext::StatementList))
            }
        };
        let end = parser.prev_token_end;
        if matches!(entry, Entry::Expression { whole: true }) && !parser.at(Kind::Eof) {
            parser.set_unexpected();
        }
        if let Some(FatalError { error, errors_len }) = parser.fatal_error.take() {
            parser.errors.truncate(errors_len);
            // The tokens read before the error, which locate it.
            let mut tokens = parser.lexer.take_tokens();
            while tokens
                .last()
                .is_some_and(|token| matches!(token.kind(), Kind::Eof | Kind::Undetermined))
            {
                tokens.pop();
            }
            // As for a program, in reading order. Of the parser's own errors only those that a
            // reader stops at before the fatal one are kept: a reserved word in strict code, and a
            // type assertion in JavaScript.
            let lexer = parser.lexer.errors.into_iter().map(ParserDiagnostic::into_diagnostic);
            let parsed = (parser.errors.into_iter())
                .filter(|error| {
                    matches!(
                        error,
                        ParserDiagnostic::strict_reserved_word { .. }
                            | ParserDiagnostic::as_in_ts { .. }
                            | ParserDiagnostic::satisfies_in_ts { .. }
                    )
                })
                .map(ParserDiagnostic::into_diagnostic);
            let diagnostics =
                in_reading_order(lexer, parsed).chain([error.into_diagnostic()]).collect();
            let irregular_whitespaces =
                std::mem::take(&mut parser.lexer.trivia_builder.irregular_whitespaces);
            let comments = parser.lexer.trivia_builder.comments.take_vec(&parser.ast);
            return Err(PartError { diagnostics, tokens, comments, irregular_whitespaces });
        }
        parser
            .errors
            .retain(|error| !matches!(error, ParserDiagnostic::strict_reserved_word { .. }));
        parser.check_unfinished_errors();
        // The token after the part has been read, but is not one of its tokens.
        let mut tokens = parser.lexer.take_tokens();
        let len = tokens.partition_point(|token| token.start() < end);
        let next_token = tokens.get(len).copied().filter(|token| token.kind() != Kind::Eof);
        tokens.truncate(len);
        // As for a program, in reading order.
        // A head ends with its own last token, so an error in the next one is not the head's.
        let head = matches!(entry, Entry::ArrowHead { .. } | Entry::BindingPattern);
        let lexer = (parser.lexer.errors.into_iter())
            .map(ParserDiagnostic::into_diagnostic)
            .filter(|error| !head || first_offset(error).is_none_or(|at| at < end));
        let parsed = parser.errors.into_iter().map(ParserDiagnostic::into_diagnostic);
        let diagnostics = in_reading_order(lexer, parsed).collect::<Diagnostics>();
        // A part with errors is not inserted, so it leaves the counter unchanged
        if let Some(counter) = next_node_id
            && diagnostics.is_empty()
        {
            counter.set(parser.ast.next_node_id.get());
        }
        let irregular_whitespaces =
            std::mem::take(&mut parser.lexer.trivia_builder.irregular_whitespaces);
        let comments = parser.lexer.trivia_builder.comments.take_vec(&parser.ast);
        Ok(PartReturn {
            part,
            end,
            comments,
            tokens,
            next_token,
            diagnostics,
            irregular_whitespaces,
        })
    }

    #[expect(clippy::cast_possible_truncation)]
    fn parse_program(&mut self, start: u32) -> Program<'a> {
        self.lexer.reserve_tokens(start);
        // Initialize by moving onto the first token.
        // Checks for hashbang comment, which can only start the source text.
        self.token = if start == 0 {
            self.lexer.first_token()
        } else {
            self.lexer.set_offset(start);
            self.lexer.first_token_without_hashbang()
        };

        let hashbang = self.parse_hashbang();
        self.ctx |= Context::TopLevel;
        let (directives, statements) =
            self.parse_directives_and_statements(StatementContext::Program);

        let span = Span::new(start, self.source_text.len() as u32);
        Program::new(
            span,
            self.source_type,
            self.source_text,
            // Populated at the end of `parse` after `flow_error` has read from `trivia_builder.comments`
            [],
            hashbang,
            directives,
            statements,
            self,
        )
    }

    fn default_context(source_type: SourceType, options: ParseOptions) -> Context {
        let mut ctx = Context::default().and_ambient(source_type.is_typescript_definition());
        if source_type.is_module() {
            // for [top-level-await](https://tc39.es/proposal-top-level-await/)
            ctx = ctx.and_await(true);
        }
        // CommonJS files are wrapped in a function, so return and `new.target`
        // are allowed at top-level
        if options.allow_return_outside_function || source_type.is_commonjs() {
            ctx = ctx.and_return(true);
        }
        if source_type.is_commonjs() {
            ctx = ctx.and_new_target(true);
        }
        ctx
    }

    /// Check for Flow declaration if the file cannot be parsed.
    /// The declaration must be [on the first line before any code](https://flow.org/en/docs/usage/#toc-prepare-your-code-for-flow)
    fn flow_error(&mut self) -> Option<ParserDiagnostic<'a>> {
        if !self.source_type.is_javascript() {
            return None;
        }
        let span = self.lexer.trivia_builder.comments.first()?.span;
        if span.source_text(self.source_text).contains("@flow") {
            self.errors.clear();
            Some(diagnostics::flow(span))
        } else {
            None
        }
    }

    fn check_unfinished_errors(&mut self) {
        // PropertyDefinition : cover_initialized_name
        // It is a Syntax Error if any source text is matched by this production.
        for cover in self.state.cover_initialized_name.values() {
            self.errors.push(diagnostics::cover_initialized_name(cover.span));
        }
    }

    #[inline]
    fn alloc<T>(&self, value: T) -> ArenaBox<'a, T> {
        ArenaBox::new_in(value, self)
    }
}

/// Create the [`ParserReturn`] for a source which failed validation (see [`ValidSource`]).
///
/// It has an empty `Program`, and 1 diagnostic.
///
/// This is not a method of [`ParserImpl`] because it does not depend on the [`ParserConfig`].
/// As a method, it would be compiled once for each config.
#[cold]
#[inline(never)]
fn invalid_parser_return<'a>(
    error: ParserDiagnostic<'a>,
    source_type: SourceType,
    allocator: &'a Allocator,
    build_module_record: bool,
) -> ParserReturn<'a> {
    let mut program = Program::dummy(allocator);
    // Same as when parsing fails for any other reason, an unambiguous source resolves to a script
    program.source_type =
        if source_type.is_unambiguous() { source_type.with_script(true) } else { source_type };

    ParserReturn {
        program,
        module_record: build_module_record.then(|| ModuleRecord::new(allocator)),
        diagnostics: error.into_diagnostic().into(),
        irregular_whitespaces: Box::default(),
        tokens: ArenaVec::new_in(&allocator),
        fatal_error: true,
        is_flow_language: false,
    }
}

impl<'a, C: ParserConfig> GetAllocator<'a> for ParserImpl<'a, C> {
    #[inline]
    fn allocator(&self) -> &'a Allocator {
        self.ast.allocator()
    }
}

impl<'a, C: ParserConfig> GetAstBuilder<'a> for ParserImpl<'a, C> {
    type Builder = ParserAstBuilder<'a>;

    #[inline]
    fn builder(&self) -> &ParserAstBuilder<'a> {
        &self.ast
    }
}

#[cfg(test)]
mod test {
    use std::path::Path;
    #[cfg(any(target_pointer_width = "64", not(debug_assertions)))]
    #[cfg(not(miri))]
    use std::{alloc::Layout, ptr::NonNull};

    use oxc_ast::ast::{
        ArrowFunctionBody, CommentKind, Expression, Statement, TSNamespaceDeclarationBody,
        TSNamespaceDeclarationKind,
    };
    use oxc_span::GetSpan;

    use super::*;

    #[test]
    fn parse_program_smoke_test() {
        let allocator = Allocator::default();
        let source_type = SourceType::default();
        let source_text = "";
        let ret = Source::from_str(source_text, source_type, &allocator).parse();
        assert!(ret.program.is_empty());
        assert!(ret.diagnostics.is_empty());
        assert!(!ret.is_flow_language);
    }

    #[test]
    fn an_assertion_in_javascript_is_reported_at_its_keyword_before_its_type() {
        for (source, code, keyword) in [
            ("x as 1x", "8016", 2),
            ("x satisfies 0b12", "8037", 2),
            ("a + (x as any) + 1x", "8016", 7),
        ] {
            let allocator = Allocator::default();
            let ret = Source::from_str(source, SourceType::mjs(), &allocator).parse();
            let first = &ret.diagnostics[0];
            assert_eq!(first.code.number.as_deref(), Some(code), "{source}");
            let label = first.labels.first().unwrap();
            assert_eq!(label.offset(), keyword, "{source}");
            assert!(ret.diagnostics.len() > 1, "{source}: the lexer error follows");
        }
    }

    #[test]
    fn a_declare_function_with_a_body_leaves_the_semicolon_after_it_a_statement() {
        let allocator = Allocator::default();
        let ret =
            Source::from_str("declare function f() {};", SourceType::ts(), &allocator).parse();
        let ends: Vec<_> = ret.program.body.iter().map(|s| s.span().end).collect();
        assert_eq!(ends, [23, 24]);
        assert!(matches!(ret.program.body[1], Statement::EmptyStatement(_)));
    }

    #[test]
    fn an_optional_chain_after_new_names_the_callee_to_call() {
        let cases = [
            ("new a?.b;", "a", 5),
            ("new a.b?.c`d`;", "a.b", 7),
            ("new (a)?.b;", "(a)", 7),
            ("new a!?.b;", "a!", 6),
            ("new a<T>?.b;", "a", 8),
            ("new (a) <T>?.b;", "(a)", 11),
            ("new a /*c*/ <T>?.b;", "a", 15),
            ("new (a /*c*/) /*d*/ <T>?.b;", "(a /*c*/)", 23),
            ("new ((a)) <T>?.b;", "((a))", 13),
        ];
        let options = ParseOptions { preserve_parens: false, ..ParseOptions::default() };
        for ((text, callee, at), options) in
            cases.into_iter().flat_map(|case| [(case, ParseOptions::default()), (case, options)])
        {
            let allocator = Allocator::default();
            let ret =
                Source::from_str(text, SourceType::ts(), &allocator).parse_with_options(options);
            let error = &ret.diagnostics[0];
            assert_eq!(error.code.number.as_deref(), Some("1209"), "{text}");
            let expected = format!(
                "Invalid optional chain from new expression. Did you mean to call '{callee}()'?"
            );
            assert_eq!(error.message, expected, "{text}");
            assert_eq!(error.labels[0].offset(), at, "{text}");
        }
    }

    #[test]
    fn an_extra_dynamic_import_argument_is_labelled_where_it_starts() {
        let allocator = Allocator::default();
        let ret = Source::from_str("import(a, b, c);", SourceType::mjs(), &allocator).parse();
        let labels: Vec<_> = ret
            .diagnostics
            .iter()
            .filter(|d| d.code.number.as_deref() == Some("1450"))
            .flat_map(|d| d.labels.iter().map(oxc_span::LabeledSpan::offset))
            .collect();
        assert_eq!(labels, [13]);
    }

    #[test]
    fn errors_worded_as_tsc_words_them_carry_its_codes() {
        let cases = [
            ("class C { @d constructor() {} }", SourceType::ts(), "1206"),
            ("({ static m() {} });", SourceType::ts(), "1042"),
            ("async enum E {}", SourceType::ts(), "1042"),
            ("readonly let x = 1;", SourceType::ts(), "1024"),
            ("({ readonly m() {} });", SourceType::ts(), "1024"),
            ("({ readonly a: 1 });", SourceType::ts(), "1042"),
            ("public function f() {}", SourceType::ts(), "1044"),
            ("namespace N { static let x = 1; }", SourceType::ts(), "1044"),
            ("function f(...a,) {}", SourceType::mjs(), "1013"),
            ("let f = ()\n=> 1;", SourceType::mjs(), "1200"),
            ("function f() { yield 1; }", SourceType::ts(), "1163"),
            ("let [...a, b] = c;", SourceType::mjs(), "2462"),
            ("function f(...a, b) {}", SourceType::mjs(), "1014"),
            ("1 = 2;", SourceType::mjs(), "2364"),
            ("@a?.b class C {}", SourceType::mjs(), "1497"),
            ("class C { accessor 'constructor' = 1; }", SourceType::mjs(), "18006"),
            ("class C { static accessor constructor = 1; }", SourceType::mjs(), "1005"),
            ("a?.b`c`;", SourceType::mjs(), "1358"),
            ("import(a, b, c);", SourceType::mjs(), "1450"),
            ("let [...a = 1] = b;", SourceType::mjs(), "1186"),
            ("function f(...a = 1) {}", SourceType::mjs(), "1048"),
            ("@d export @e class C {}", SourceType::mjs(), "8038"),
            ("class C { set a(...b) {} }", SourceType::mjs(), "1053"),
        ];
        let mut missing = Vec::new();
        for (source, source_type, code) in cases {
            let allocator = Allocator::default();
            let ret = Source::from_str(source, source_type, &allocator).parse();
            if !ret.diagnostics.iter().any(|d| d.code.number.as_deref() == Some(code)) {
                let messages: Vec<_> =
                    ret.diagnostics.iter().map(|d| d.message.to_string()).collect();
                missing.push((source, code, messages));
            }
        }
        assert!(missing.is_empty(), "{missing:#?}");
    }

    #[test]
    fn a_declare_accessor_keeps_its_modifier_and_its_error() {
        let allocator = Allocator::default();
        let source = "class C { declare accessor a: number; accessor b = 1; }";
        let ret = Source::from_str(source, SourceType::ts(), &allocator).parse();
        assert_eq!(ret.diagnostics.len(), 1, "{:?}", ret.diagnostics);
        let Statement::ClassDeclaration(class) = &ret.program.body[0] else { unreachable!() };
        let declares: Vec<bool> = (class.body.body.iter())
            .map(|element| match element {
                oxc_ast::ast::ClassElement::AccessorProperty(p) => p.declare,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(declares, [true, false]);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn parse_expression_at_stops_where_the_expression_ends() {
        let cases = [
            ("<p>{a + b}</p>", 4, SourceType::default(), (4, 9)),
            ("{#if ok}", 5, SourceType::default(), (5, 7)),
            ("{`${x}`}", 1, SourceType::default(), (1, 7)),
            ("{/}/.test(s)}", 1, SourceType::default(), (1, 12)),
            ("{({ a: 1 }).a}", 1, SourceType::default(), (1, 13)),
            ("{x as T}", 1, SourceType::ts(), (1, 7)),
            ("<p>{ü}</p>", 4, SourceType::default(), (4, 6)),
            ("a + b", 0, SourceType::default(), (0, 5)),
        ];
        for (source, start, source_type, (expr_start, end)) in cases {
            let allocator = Allocator::default();
            let ret = Parser::new(&allocator, source, source_type)
                .parse_expression_at(start)
                .unwrap_or_else(|errors| panic!("{source}: {errors:?}"));
            assert_eq!(
                (ret.expression.span().start, ret.expression.span().end, ret.end),
                (expr_start, end, end),
                "{source}"
            );
        }
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn with_start_parses_a_program_in_place() {
        // `<script lang="ts">` ends at byte 26, `</script>` starts at byte 52.
        let source = "<p>x</p><script lang=\"ts\">let a: number = 1; // one\n</script>";
        let (start, end) = (26, 52);
        let allocator = Allocator::default();
        let ret = Parser::new(&allocator, &source[..end as usize], SourceType::ts())
            .with_start(start)
            .parse();
        assert!(ret.diagnostics.is_empty(), "{:?}", ret.diagnostics);
        assert_eq!((ret.program.span.start, ret.program.span.end), (start, end));
        let text = |span: Span| &source[span.start as usize..span.end as usize];
        assert_eq!(text(ret.program.body[0].span()), "let a: number = 1;");
        assert_eq!(text(ret.program.comments[0].span), "// one");
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn with_start_reaches_parse_expression() {
        let allocator = Allocator::default();
        let expr = Parser::new(&allocator, "<p>{a + b", SourceType::default())
            .with_start(4)
            .parse_expression()
            .unwrap();
        assert_eq!((expr.span().start, expr.span().end), (4, 9));
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn parse_expression_at_returns_comments_up_to_the_next_token() {
        let source = "<p>{/* a */ x /* b */}</p><!-- c -->";
        let allocator = Allocator::default();
        let ret =
            Parser::new(&allocator, source, SourceType::default()).parse_expression_at(4).unwrap();
        let text = |span: Span| &source[span.start as usize..span.end as usize];
        let comments = ret.comments.iter().map(|comment| text(comment.span)).collect::<Vec<_>>();
        assert_eq!(comments, ["/* a */", "/* b */"]);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn parse_expression_at_returns_the_expression_tokens() {
        let source = "{a + b}";
        let allocator = Allocator::default();
        let ret = Parser::new(&allocator, source, SourceType::default())
            .with_config(TokensParserConfig)
            .parse_expression_at(1)
            .unwrap();
        let kinds = ret.tokens.iter().map(Token::kind).collect::<Vec<_>>();
        assert_eq!(kinds, [Kind::Ident, Kind::Plus, Kind::Ident]);

        let ret =
            Parser::new(&allocator, source, SourceType::default()).parse_expression_at(1).unwrap();
        assert!(ret.tokens.is_empty());
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn parse_expression_at_reserves_tokens_for_the_part_not_the_whole_text() {
        // A host parses each expression of a long document; reserving a token per byte of the
        // whole document for each of them grows the arena with the square of the document.
        let source = format!("{{a + b}}{}", " ".repeat(1 << 20));
        let allocator = Allocator::default();
        let ret = Parser::new(&allocator, &source, SourceType::default())
            .with_config(TokensParserConfig)
            .parse_expression_at(1)
            .unwrap();
        assert_eq!(ret.tokens.len(), 3);
        assert!(allocator.used_bytes() < 1 << 16, "{} bytes", allocator.used_bytes());
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn a_part_returns_the_token_it_stopped_at_and_lexes_no_further() {
        let allocator = Allocator::default();
        // The statement ends before `}`, which the parser read to see that.
        let source = "{const x} y z";
        let ret = Parser::new(&allocator, source, SourceType::default())
            .with_config(TokensParserConfig)
            .parse_statement_at(1)
            .unwrap();
        let next = ret.next_token.expect("the token after the statement");
        assert_eq!((next.kind(), next.start()), (Kind::RCurly, 8));
        assert!(ret.tokens.iter().all(|token| token.end() <= 8));
        // A fatal error keeps the tokens read up to the one it stopped at, and no later one.
        let source = "{foo bar} y z";
        let error = Parser::new(&allocator, source, SourceType::ts())
            .with_config(TokensParserConfig)
            .parse_statement_at(1)
            .err()
            .expect("`foo bar` is no statement");
        let read: Vec<_> = error.tokens.iter().map(|token| (token.kind(), token.start())).collect();
        assert_eq!(read.first(), Some(&(Kind::Ident, 1)));
        assert_eq!(read.last(), Some(&(Kind::Ident, 5)));
        assert!(read.iter().all(|&(_, start)| start < 8));
        // Without tokens, there is no token after the statement either.
        let ret = Parser::new(&allocator, "{const x}", SourceType::default())
            .parse_statement_at(1)
            .unwrap();
        assert!(ret.next_token.is_none());
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn parse_statement_at_stops_where_the_statement_ends() {
        let cases = [
            ("{let a = 1, b = 2}", 1, SourceType::default(), "let a = 1, b = 2"),
            ("{const x = y;}", 1, SourceType::default(), "const x = y;"),
            ("{let a = /}/.source}", 1, SourceType::default(), "let a = /}/.source"),
            ("{let a: T = b}", 1, SourceType::ts(), "let a: T = b"),
        ];
        for (source, start, source_type, text) in cases {
            let allocator = Allocator::default();
            let ret = Parser::new(&allocator, source, source_type)
                .parse_statement_at(start)
                .unwrap_or_else(|errors| panic!("{source}: {errors:?}"));
            let span = ret.statement.span();
            assert_eq!(&source[span.start as usize..span.end as usize], text, "{source}");
            assert_eq!(ret.end, span.end, "{source}");
            assert!(matches!(ret.statement, Statement::VariableDeclaration(_)), "{source}");
        }
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn parse_parameters_at_stops_after_the_closing_parenthesis() {
        // The ends acorn's `parseFunctionParams` and `tsParseTypeParameters` give.
        let cases = [
            ("{#snippet row(a = ')')}", 13, false, SourceType::default(), 22),
            ("{#snippet row(a /* ) */)}", 13, false, SourceType::default(), 24),
            ("{#snippet row(a = /\\)/)}", 13, false, SourceType::default(), 23),
            ("{#snippet row(a = `)`)}", 13, false, SourceType::default(), 22),
            ("{#snippet row()}", 13, false, SourceType::default(), 15),
            ("{#snippet row(cb: (x: ')') => void)}", 13, false, SourceType::ts(), 35),
            ("{#snippet foo<T extends '>'>(x: T)}", 13, true, SourceType::ts(), 28),
            ("{#snippet foo<const T, U = A<B>>()}", 13, true, SourceType::ts(), 32),
        ];
        for (source, start, types, source_type, end) in cases {
            let allocator = Allocator::default();
            let parser = Parser::new(&allocator, source, source_type);
            let ret = if types {
                parser.parse_type_parameters_at(start)
            } else {
                parser.parse_parameters_at(start)
            }
            .unwrap_or_else(|errors| panic!("{source}: {errors:?}"));
            assert!(ret.diagnostics.is_empty(), "{source}");
            assert_eq!((ret.expression.span().start, ret.end), (start, end), "{source}");
            let Expression::ArrowFunctionExpression(arrow) = &ret.expression else {
                panic!("{source}: not an arrow function");
            };
            assert_eq!(arrow.type_parameters.is_some(), types, "{source}");
            let ArrowFunctionBody::FunctionBody(body) = &arrow.body else {
                panic!("{source}: a body that is an expression");
            };
            assert!(body.statements.is_empty(), "{source}");
        }
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn parse_parameters_at_reports_the_token_that_ends_the_list_early() {
        let allocator = Allocator::default();
        let source = "{#snippet children(hi{/snippet}";
        let Err(error) =
            Parser::new(&allocator, source, SourceType::default()).parse_parameters_at(18)
        else {
            panic!("{source}: read");
        };
        // acorn stops at the `{` at 21.
        let first = error.diagnostics.iter().next().expect("an error");
        assert_eq!(first.labels.first().map(oxc_span::LabeledSpan::offset), Some(21));
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn parse_binding_pattern_at_stops_where_the_pattern_or_its_type_ends() {
        let cases = [
            ("{#each a as { b = /}/ }, i}", 12, SourceType::default(), 23),
            ("{#each a as [b = /[\\]]/g] (b)}", 12, SourceType::default(), 25),
            ("{#each a as { b /* } */ } (b)}", 12, SourceType::default(), 25),
            ("{:then { b = `${'}'}}` }}", 7, SourceType::default(), 24),
            ("{:then b = 1}", 7, SourceType::default(), 8),
            ("{:then { b } `}", 7, SourceType::default(), 12),
            ("{:then b: number}", 7, SourceType::default(), 8),
            ("{:then b: { c: '}' }}", 7, SourceType::ts(), 20),
            ("{#each a as { b }: B<'>'>, i}", 12, SourceType::ts(), 25),
        ];
        for (source, start, source_type, end) in cases {
            let allocator = Allocator::default();
            let ret = Parser::new(&allocator, source, source_type)
                .parse_binding_pattern_at(start)
                .unwrap_or_else(|errors| panic!("{source}: {errors:?}"));
            assert!(ret.diagnostics.is_empty(), "{source}");
            assert_eq!((ret.expression.span().start, ret.end), (start, end), "{source}");
            let Expression::ArrowFunctionExpression(arrow) = &ret.expression else {
                panic!("{source}: not an arrow function");
            };
            assert_eq!(arrow.params.items.len(), 1, "{source}");
            assert!(arrow.params.items[0].initializer.is_none(), "{source}");
        }
        for source in ["{:then { b ]}", "{:then { b = (1 }}", "{:then 'b'}"] {
            let allocator = Allocator::default();
            let ret =
                Parser::new(&allocator, source, SourceType::default()).parse_binding_pattern_at(7);
            assert!(ret.is_err(), "{source}");
        }
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn parse_statement_at_reports_errors_in_the_statement() {
        let allocator = Allocator::default();
        let result =
            Parser::new(&allocator, "{let a = }", SourceType::default()).parse_statement_at(1);
        assert!(result.is_err());
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn parse_expression_at_returns_a_recoverable_error_with_the_expression() {
        let allocator = Allocator::default();
        let ret = Parser::new(&allocator, "{<string>() => a}", SourceType::ts())
            .parse_expression_at(1)
            .unwrap();
        assert!(matches!(ret.expression, Expression::ArrowFunctionExpression(_)));
        assert_eq!(ret.end, 16);
        let codes = ret.diagnostics.iter().map(|d| d.code.to_string()).collect::<Vec<_>>();
        assert_eq!(codes, ["TS(2368)"]);
    }

    #[test]
    fn javascript_errors_carry_tsc_codes() {
        for (source, code) in [
            ("let a = ();", "TS(1109)"),
            ("let a = /b", "TS(1161)"),
            ("let a = 1 let b = 2", "TS(1005)"),
            ("class A { x? = 1 }", "TS(8009)"),
        ] {
            let allocator = Allocator::default();
            let ret = Source::from_str(source, SourceType::mjs(), &allocator).parse();
            let codes = ret.diagnostics.iter().map(|d| d.code.to_string()).collect::<Vec<_>>();
            assert_eq!(codes.first().map(String::as_str), Some(code), "{source}");
        }
    }

    #[test]
    fn an_unassignable_target_of_a_parameter_default_is_reported_as_the_assignment() {
        let allocator = Allocator::default();
        let ret = Source::from_str("([(f())] = []) => 1", SourceType::mjs(), &allocator).parse();
        let found = ret.diagnostics.iter().map(|d| (d.code.to_string(), d.labels[0].offset()));
        assert_eq!(
            found.collect::<Vec<_>>(),
            [("TS(2364)".to_owned(), 2)],
            "{:?}",
            ret.diagnostics
        );
    }

    #[test]
    fn an_optional_rest_element_of_an_arrow_parameter_expects_an_expression_after_its_question_mark()
     {
        for source in ["([...a?]) => {}", "({...a?}) => {}"] {
            let allocator = Allocator::default();
            let ret = Source::from_str(source, SourceType::ts(), &allocator).parse();
            let found = ret.diagnostics.iter().map(|d| (d.code.to_string(), d.labels[0].offset()));
            assert_eq!(found.collect::<Vec<_>>(), [("TS(1109)".to_owned(), 7)], "{source}");
            assert!(!ret.fatal_error, "{source}");
        }
    }

    #[test]
    fn errors_are_listed_in_the_order_the_source_is_read() {
        let allocator = Allocator::default();
        let source = "(f()) = 1; let 1a;";
        let ret = Source::from_str(source, SourceType::mjs(), &allocator).parse();
        let at = ret.diagnostics.iter().map(|d| d.labels[0].offset()).collect::<Vec<_>>();
        assert_eq!(at, [0, 16], "{:?}", ret.diagnostics);
    }

    #[test]
    fn a_target_that_cannot_be_assigned_stays_in_the_tree() {
        for source in [
            "(() => 1) = 1;",
            "[(() => 1)] = o;",
            "for ((() => 1) of o);",
            "(() => 1)++;",
            "(() => 1 as T) = 1;",
        ] {
            let allocator = Allocator::default();
            let ret = Source::from_str(source, SourceType::ts(), &allocator).parse();
            assert!(!ret.fatal_error && !ret.diagnostics.is_empty(), "{source}");
            let tree = ret.program.to_pretty_estree_json(true, false);
            assert!(tree.contains("ArrowFunctionExpression"), "{source}");
        }
    }

    #[test]
    fn a_strict_reserved_word_before_a_fatal_error_comes_first() {
        let first = |source: &str, source_type: SourceType| {
            let allocator = Allocator::default();
            let ret = Source::from_str(source, source_type, &allocator).parse();
            ret.diagnostics.first().map(|d| (d.code.to_string(), ret.diagnostics.len()))
        };
        assert_eq!(first("public;\nfoo(;", SourceType::mjs()), Some(("TS(1212)".into(), 2)));
        assert_eq!(
            first("interface $$Events {}", SourceType::mjs()).map(|f| f.0),
            Some("TS(1212)".into())
        );
        // Semantic reports the word when the program parses, and a script is not strict.
        assert_eq!(first("public;", SourceType::mjs()), None);
        assert_eq!(first("public;\nfoo(;", SourceType::cjs()).map(|f| f.1), Some(1));
        // An ambient declaration and a TypeScript interface read no reserved word.
        assert_eq!(
            first("declare let public: number;\nfoo(;", SourceType::ts()).map(|f| f.1),
            Some(1)
        );
        assert_eq!(first("interface A {}\nfoo(;", SourceType::ts()).map(|f| f.1), Some(1));
        let module_ts = SourceType::ts().with_module(true);
        assert_eq!(first("let = ;", module_ts).map(|f| f.0), Some("TS(1212)".into()));
        let allocator = Allocator::default();
        let errors = Source::from_str("public(", SourceType::mjs(), &allocator)
            .parse_expression()
            .unwrap_err();
        assert_eq!(errors.first().map(|d| d.code.to_string()), Some("TS(1212)".into()));
        let allocator = Allocator::default();
        assert!(
            Source::from_str("public", SourceType::mjs(), &allocator).parse_expression().is_ok()
        );
    }

    #[test]
    fn a_fatal_error_keeps_the_tokens_read_before_it() {
        let allocator = Allocator::default();
        let ret = Source::from_str("let a = 1 let b = 2", SourceType::mjs(), &allocator)
            .parse_with_config(ParseOptions::default(), config::TokensParserConfig);
        assert!(ret.fatal_error);
        let starts = ret.tokens.iter().map(Token::start).collect::<Vec<_>>();
        assert_eq!(starts.first(), Some(&0));
        assert!(starts.contains(&10), "the token after the missing semicolon: {starts:?}");
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn a_part_that_stops_keeps_the_comments_read_before_it() {
        let allocator = Allocator::default();
        let Err(error) = Parser::new(&allocator, "{(a /* c\nd */\nas T)}", SourceType::ts())
            .parse_expression_at(1)
        else {
            panic!("the part parses");
        };
        let spans = error.comments.iter().map(|c| (c.span.start, c.span.end)).collect::<Vec<_>>();
        assert_eq!(spans, [(4, 13)]);
    }

    #[test]
    fn a_part_reports_the_lexer_error_before_its_fatal_error() {
        let allocator = Allocator::default();
        let errors = Source::from_str("1>x</div>", SourceType::mjs(), &allocator)
            .parse_expression()
            .unwrap_err();
        assert_eq!(errors.first().map(|d| d.code.to_string()), Some("TS(1161)".into()));
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn parse_statement_at_returns_a_recoverable_error_with_the_statement() {
        let allocator = Allocator::default();
        let ret = Parser::new(&allocator, "{let x!: number = 1}", SourceType::ts())
            .parse_statement_at(1)
            .unwrap();
        assert!(matches!(ret.statement, Statement::VariableDeclaration(_)));
        assert_eq!(ret.diagnostics.len(), 1);
    }

    #[test]
    fn parse_expression_keeps_rejecting_a_recoverable_error() {
        let allocator = Allocator::default();
        let result =
            Source::from_str("<string>() => a", SourceType::ts(), &allocator).parse_expression();
        assert!(result.is_err());
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn parse_expression_at_reports_errors_in_the_expression() {
        let allocator = Allocator::default();
        let result = Parser::new(&allocator, "{a +}", SourceType::default()).parse_expression_at(1);
        assert!(result.is_err());
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn a_fatal_part_keeps_an_assertion_in_javascript_before_the_lexer_error() {
        for (source, code) in [("{x as 1x}", "8016"), ("{x satisfies \"a}", "8037")] {
            let allocator = Allocator::default();
            let Err(error) =
                Parser::new(&allocator, source, SourceType::default()).parse_expression_at(1)
            else {
                panic!("{source}");
            };
            let first = &error.diagnostics[0];
            assert_eq!(first.code.number.as_deref(), Some(code), "{source}");
            assert_eq!(first.labels[0].offset(), 3, "{source}");
            assert!(error.diagnostics.len() > 1, "{source}: the lexer error follows");
        }
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn a_part_reports_its_errors_in_reading_order() {
        let allocator = Allocator::default();
        let source = "{x as \\u00}";
        let ret = Parser::new(&allocator, source, SourceType::default()).parse_expression_at(1);
        let diagnostics = ret.map_or_else(|e| e.diagnostics, |ret| ret.diagnostics);
        let at: Vec<_> = diagnostics.iter().map(|d| d.labels[0].offset()).collect();
        assert_eq!(diagnostics[0].code.number.as_deref(), Some("8016"));
        assert!(at.is_sorted(), "{at:?}");
    }

    #[test]
    #[should_panic(expected = "not a character boundary")]
    #[expect(clippy::disallowed_methods, reason = "tests an entry point only `Parser` has")]
    fn parse_expression_at_rejects_an_offset_inside_a_character() {
        let allocator = Allocator::default();
        let _ = Parser::new(&allocator, "{ü}", SourceType::default()).parse_expression_at(2);
    }

    #[test]
    fn parse_expression_smoke_test() {
        let allocator = Allocator::default();
        let source_type = SourceType::default();
        let source_text = "a";
        let source = Source::from_str(source_text, source_type, &allocator);
        let expr = source.parse_expression().unwrap();
        assert!(matches!(expr, Expression::Identifier(_)));
    }

    #[test]
    fn parse_expression_rejects_trailing_tokens() {
        let allocator = Allocator::default();
        let source_type = SourceType::default();
        for source_text in ["a b", "a;", "let x = 1"] {
            let source = Source::from_str(source_text, source_type, &allocator);
            assert!(source.parse_expression().is_err());
        }
    }

    #[test]
    fn a_name_escape_of_a_character_no_name_holds_is_at_its_backslash() {
        let allocator = Allocator::default();
        let source_type = SourceType::ts();
        for (source, at) in
            [("let a\\u0020 = 1;", 5), ("let \\u0020a = 1;", 4), ("let a\\u{20} = 1;", 5)]
        {
            let ret = Source::from_str(source, source_type, &allocator).parse();
            let error = &ret.diagnostics[0];
            assert_eq!(error.code.number.as_deref(), Some("1127"), "{source}");
            let label = &error.labels[0];
            assert_eq!((label.offset(), label.len()), (at, 0), "{source}");
        }
    }

    #[test]
    fn a_modifier_name_in_parentheses_takes_a_type_assertion() {
        let allocator = Allocator::default();
        let source_type = SourceType::ts();
        for source in [
            "let v = (accessor as string);",
            "let v = (accessor satisfies string);",
            "let v = (readonly satisfies string);",
        ] {
            let ret = Source::from_str(source, source_type, &allocator).parse();
            assert!(ret.diagnostics.is_empty(), "{source}: {:?}", ret.diagnostics);
        }
    }

    #[test]
    fn an_unclosed_jsx_tag_at_the_end_names_its_opening_tag() {
        let allocator = Allocator::default();
        let source_type = SourceType::jsx();
        for (source, code, start) in [
            ("let v = <number>1;", "17008", 9),
            ("let v = <a><b></b>1;", "17008", 9),
            ("let v = <>1;", "17014", 8),
        ] {
            let ret = Source::from_str(source, source_type, &allocator).parse();
            let error = ret.diagnostics.first().unwrap();
            assert_eq!(error.code.number.as_deref(), Some(code), "{source}");
            let label = error.labels.first().unwrap();
            assert_eq!(label.offset(), start, "{source}");
        }
    }

    #[test]
    fn an_optional_chain_target_has_its_own_code() {
        // tsc 5's first error and its start for each target.
        let allocator = Allocator::default();
        for (source, code, start) in [
            ("a?.b = 1", "2779", 0),
            ("(a?.b) = 1", "2779", 0),
            ("a?.b += 1", "2779", 0),
            ("a?.b++", "2777", 0),
            ("++a?.b", "2777", 2),
            ("for (a?.b in x);", "2780", 5),
            ("for (a?.b of x);", "2781", 5),
            ("[a?.b] = x", "2779", 1),
            ("[...a?.b] = x", "2779", 4),
            ("({...a?.b} = y)", "2778", 5),
            ("({x: a?.b} = y)", "2779", 5),
            ("(a?.b)! = 1", "2779", 0),
            ("(a?.b as any) = 1", "2779", 0),
            ("f() = 1", "2364", 0),
        ] {
            let ret = Source::from_str(source, SourceType::ts(), &allocator).parse();
            let error = ret.diagnostics.first().unwrap();
            assert_eq!(error.code.number.as_deref(), Some(code), "{source}");
            let label = error.labels.first().unwrap();
            assert_eq!(label.offset(), start, "{source}");
        }
    }

    #[test]
    fn asserted_exponentiation_preserve_parens() {
        for preserve_parens in [true, false] {
            for source_text in [
                "(-value) as number ** 2",
                "(-value as number) ** 2",
                "(-value) as any satisfies number ** 2",
                "(<number>value) satisfies number ** 2",
                "async () => (await value) as number ** 2",
            ] {
                let allocator = Allocator::default();
                let source = Source::from_str(source_text, SourceType::ts(), &allocator);
                let result = source.parse_expression_with_options(ParseOptions {
                    preserve_parens,
                    ..ParseOptions::default()
                });
                assert!(result.is_ok(), "{source_text}, preserve_parens={preserve_parens}");
            }

            for (source_text, operand) in [
                ("-value as any satisfies number ** 2", "-value"),
                ("<number>value as number ** 2", "<number>value"),
                ("async () => await value as number ** 2", "await value"),
            ] {
                let allocator = Allocator::default();
                let source = Source::from_str(source_text, SourceType::ts(), &allocator);
                let diagnostics = source
                    .parse_expression_with_options(ParseOptions {
                        preserve_parens,
                        ..ParseOptions::default()
                    })
                    .unwrap_err();
                assert_eq!(
                    diagnostics.len(),
                    1,
                    "{source_text}, preserve_parens={preserve_parens}"
                );
                let label = &diagnostics[0].labels[0];
                let start = label.offset() as usize;
                let end = start + label.len() as usize;
                assert_eq!(&source_text[start..end], operand);
            }
        }
    }

    /// An unparenthesized instantiation gives its type arguments to the call, `new`, tag or superclass.
    /// A parenthesized one stays whole as in TypeScript, also when the parentheses are not preserved.
    #[test]
    fn parenthesized_instantiation_expression() {
        for preserve_parens in [true, false] {
            // (source, keeps instantiation, outer has type arguments)
            for (source_text, expected) in [
                ("a<b>()", (false, true)),
                ("(a<b>)()", (true, false)),
                ("new a<b>()", (false, true)),
                ("new a<b>", (false, true)),
                ("new (a<b>)()", (true, false)),
                ("new (a<b>)", (true, false)),
                ("a<b>``", (false, true)),
                ("(a<b>)``", (true, false)),
                ("class extends B<T> {}", (false, true)),
                ("class extends (B<T>) {}", (true, false)),
                ("class extends (B<T>)<U> {}", (true, true)),
            ] {
                let allocator = Allocator::default();
                let source = Source::from_str(source_text, SourceType::ts(), &allocator);
                let expr = source
                    .parse_expression_with_options(ParseOptions {
                        preserve_parens,
                        ..ParseOptions::default()
                    })
                    .unwrap_or_else(|_| panic!("{source_text}, preserve_parens={preserve_parens}"));
                let (target, type_arguments) = match &expr {
                    Expression::CallExpression(call) => (&call.callee, &call.type_arguments),
                    Expression::NewExpression(new) => (&new.callee, &new.type_arguments),
                    Expression::TaggedTemplateExpression(tagged) => {
                        (&tagged.tag, &tagged.type_arguments)
                    }
                    Expression::ClassExpression(class) => {
                        let heritage = class.heritage.as_ref().unwrap();
                        (&heritage.expression, &heritage.type_arguments)
                    }
                    _ => unreachable!("{source_text}"),
                };
                let actual = (
                    matches!(
                        target.without_parentheses(),
                        Expression::TSInstantiationExpression(_)
                    ),
                    type_arguments.is_some(),
                );
                assert_eq!(actual, expected, "{source_text}, preserve_parens={preserve_parens}");
            }
        }
    }

    /// Only a bare array or object is a pattern in a `for-in` or `for-of` head,
    /// also when the parentheses are not preserved.
    #[test]
    fn parenthesized_for_in_of_pattern() {
        let allocator = Allocator::default();
        for preserve_parens in [true, false] {
            let options = ParseOptions { preserve_parens, ..ParseOptions::default() };
            for source in
                ["for ([x] of xs);", "for ({x} in xs);", "for ((x) of xs);", "for (([x]);;);"]
            {
                let ret = Source::from_str(source, SourceType::default(), &allocator)
                    .parse_with_options(options);
                assert!(ret.diagnostics.is_empty(), "{source}, preserve_parens={preserve_parens}");
            }

            for target in ["([x])", "({x})", "([1])"] {
                for keyword in ["in", "of"] {
                    let source = format!("for ({target} {keyword} xs);");
                    let ret = Source::from_str(&source, SourceType::default(), &allocator)
                        .parse_with_options(options);
                    assert_eq!(
                        ret.diagnostics.len(),
                        1,
                        "{source}, preserve_parens={preserve_parens}"
                    );
                    let label = &ret.diagnostics[0].labels[0];
                    let start = label.offset() as usize;
                    assert_eq!(
                        &source[start..start + label.len() as usize],
                        target,
                        "{source}, preserve_parens={preserve_parens}"
                    );
                }
            }
        }
    }

    /// A nested assignment target cannot be a parenthesized array, object or assignment,
    /// also when the parentheses are not preserved.
    #[test]
    fn parenthesized_nested_assignment_target() {
        let allocator = Allocator::default();
        for preserve_parens in [true, false] {
            let options = ParseOptions { preserve_parens, ..ParseOptions::default() };
            for source in
                ["[(x)] = y", "[(x.y)] = z", "({ a: (x) } = y)", "[(x) = y] = z", "[x = ([])] = y"]
            {
                let ret = Source::from_str(source, SourceType::default(), &allocator)
                    .parse_with_options(options);
                assert!(ret.diagnostics.is_empty(), "{source}, preserve_parens={preserve_parens}");
            }

            // As a script, `[a] = …` is inside parentheses. As a module, it is an array element.
            let source = "await /' /; [/*', (//*/\n[a] = await /' /] = y; /*')//*/\nexport {}";
            let ret = Source::from_str(source, SourceType::unambiguous(), &allocator)
                .parse_with_options(options);
            assert!(ret.diagnostics.is_empty(), "{source}, preserve_parens={preserve_parens}");

            for (source, target) in [
                ("[([])] = y", "([])"),
                ("[(([]))] = y", "(([]))"),
                ("[(x = y)] = z", "(x = y)"),
                ("({ a: ({}) } = y)", "({})"),
                ("[...([])] = y", "([])"),
                ("for ([([])] of xs);", "([])"),
                ("([([])]) = y", "([([])])"),
            ] {
                let ret = Source::from_str(source, SourceType::default(), &allocator)
                    .parse_with_options(options);
                assert_eq!(ret.diagnostics.len(), 1, "{source}, preserve_parens={preserve_parens}");
                let label = &ret.diagnostics[0].labels[0];
                let start = label.offset() as usize;
                assert_eq!(
                    &source[start..start + label.len() as usize],
                    target,
                    "{source}, preserve_parens={preserve_parens}"
                );
            }

            let source = "({ ...({}) } = y)";
            let ret = Source::from_str(source, SourceType::default(), &allocator)
                .parse_with_options(options);
            assert_eq!(ret.diagnostics.len(), 2, "preserve_parens={preserve_parens}");
            let label = &ret.diagnostics[1].labels[0];
            let start = label.offset() as usize;
            assert_eq!(
                &source[start..start + label.len() as usize],
                "({})",
                "preserve_parens={preserve_parens}"
            );
        }
    }

    #[test]
    fn simple_arrow_no_side_effects_annotations() {
        for source_text in [
            "/*#__NO_SIDE_EFFECTS__*/ value => value",
            "/*#__NO_SIDE_EFFECTS__*/ async value => value",
            "/*#__NO_SIDE_EFFECTS__*/ async of => of",
        ] {
            let allocator = Allocator::default();
            let source = Source::from_str(source_text, SourceType::default(), &allocator);
            let expr = source.parse_expression().unwrap();
            let Expression::ArrowFunctionExpression(arrow) = expr else { panic!("{source_text}") };
            assert!(arrow.pure, "{source_text}");
        }
    }

    #[test]
    fn identifier_continuation_pure_annotations() {
        for source_text in [
            "/*#__PURE__*/ callee()",
            "/*#__PURE__*/ callee<T>()",
            "/*#__PURE__*/ callee!.method()",
        ] {
            let allocator = Allocator::default();
            let source = Source::from_str(source_text, SourceType::ts(), &allocator);
            let expr = source.parse_expression().unwrap();
            let Expression::CallExpression(call) = expr else { panic!("{source_text}") };
            assert!(call.pure, "{source_text}");
        }

        // Check both the assignment-expression entry and a binary RHS continuation.
        for (source_text, annotated_left) in [
            ("/*#__PURE__*/ callee() + other()", true),
            ("other() + /*#__PURE__*/ callee()", false),
        ] {
            let allocator = Allocator::default();
            let source = Source::from_str(source_text, SourceType::default(), &allocator);
            let expr = source.parse_expression().unwrap();
            let Expression::BinaryExpression(binary) = expr else { panic!("{source_text}") };
            let Expression::CallExpression(left) = &binary.left else { panic!("{source_text}") };
            let Expression::CallExpression(right) = &binary.right else { panic!("{source_text}") };
            assert_eq!(left.pure, annotated_left, "{source_text}");
            assert_eq!(right.pure, !annotated_left, "{source_text}");
        }
    }

    #[test]
    fn flow_error() {
        let allocator = Allocator::default();
        let source_type = SourceType::default();
        let sources = [
            "// @flow\nasdf adsf",
            "/* @flow */\n asdf asdf",
            "/**
             * @flow
             */
             asdf asdf
             ",
            "/* @flow */ super;",
        ];
        for source_text in sources {
            let ret = Source::from_str(source_text, source_type, &allocator).parse();
            assert!(ret.is_flow_language);
            assert_eq!(ret.diagnostics.len(), 1);
            assert_eq!(ret.diagnostics.first().unwrap().to_string(), "Flow is not supported");
        }
    }

    #[test]
    fn ts_module_declaration() {
        let allocator = Allocator::default();
        let source_type = SourceType::from_path(Path::new("module.ts")).unwrap();
        let source_text =
            "declare module 'test'; namespace Foo.Bar {} module Baz {} declare module 'raw' {}";
        let ret = Source::from_str(source_text, source_type, &allocator).parse();
        assert!(ret.diagnostics.is_empty());

        let Statement::TSExternalModuleDeclaration(external) = &ret.program.body[0] else {
            panic!("expected external module declaration");
        };
        assert_eq!(external.id.value, "test");
        assert!(external.body.is_none());
        assert!(external.declare);

        let Statement::TSNamespaceDeclaration(namespace) = &ret.program.body[1] else {
            panic!("expected namespace declaration");
        };
        assert_eq!(namespace.id.name, "Foo");
        assert_eq!(namespace.kind, TSNamespaceDeclarationKind::Namespace);
        let TSNamespaceDeclarationBody::TSNamespaceDeclaration(inner) = &namespace.body else {
            panic!("expected dotted namespace declaration");
        };
        assert_eq!(inner.id.name, "Bar");

        let Statement::TSNamespaceDeclaration(module) = &ret.program.body[2] else {
            panic!("expected identifier module declaration");
        };
        assert_eq!(module.id.name, "Baz");
        assert_eq!(module.kind, TSNamespaceDeclarationKind::Module);

        let Statement::TSExternalModuleDeclaration(external) = &ret.program.body[3] else {
            panic!("expected external module declaration");
        };
        assert_eq!(external.id.value, "raw");
        assert!(external.body.is_some());
        assert!(external.declare);
    }

    #[test]
    fn surrogate_halves_join_across_escape_forms() {
        let allocator = Allocator::default();
        let source_type = SourceType::default();
        // Each spelling escapes U+1F600 as its two surrogate halves.
        let escapes = [
            r"\uD83D\uDE00",
            r"\u{D83D}\u{DE00}",
            r"\uD83D\u{DE00}",
            r"\u{D83D}\uDE00",
            // A LineContinuation contributes no code units, so the halves are adjacent.
            "\\uD83D\\\n\\uDE00",
        ];
        for escape in escapes {
            let source_text = format!("'{escape}'");
            let source = Source::from_str(&source_text, source_type, &allocator);
            let expr = source.parse_expression().unwrap();
            let Expression::StringLiteral(literal) = expr else { panic!("{source_text}") };
            assert_eq!(literal.value.as_str(), Some("😀"), "{source_text}");

            let source = format!("`{escape}`");
            let expr =
                Source::from_str(&source, source_type, &allocator).parse_expression().unwrap();
            let Expression::TemplateLiteral(template) = expr else { panic!("{source}") };
            let cooked = template.quasis[0].value.cooked.and_then(oxc_str::JSStr::as_str);
            assert_eq!(cooked, Some("😀"), "{source}");
        }
    }

    #[test]
    fn template_raw_normalizes_line_terminators() {
        // `(raw, cooked)` of each quasi, as `strings.raw` and `strings` in a tag function (V8).
        type Quasis = &'static [(&'static str, Option<&'static str>)];
        let allocator = Allocator::default();
        let source_type = SourceType::default();
        let cases: &[(&str, Quasis)] = &[
            ("tag`\\unicode\r\n`", &[("\\unicode\n", None)]),
            ("tag`\\xZ\r`", &[("\\xZ\n", None)]),
            ("tag`\\xZ\r\r\n`", &[("\\xZ\n\n", None)]),
            ("tag`a\r\n\\u{}`", &[("a\n\\u{}", None)]),
            ("tag`\\\r\n\\8`", &[("\\\n\\8", None)]),
            (
                "tag`h\\xZ\r\n${0}m\\u{}\r${1}t\\8\r\n`",
                &[("h\\xZ\n", None), ("m\\u{}\n", None), ("t\\8\n", None)],
            ),
            ("tag`\\n\r\n`", &[("\\n\n", Some("\n\n"))]),
            ("tag`a\\\rb`", &[("a\\\nb", Some("ab"))]),
            ("tag`ok\r\n`", &[("ok\n", Some("ok\n"))]),
            ("tag`ok\rx`", &[("ok\nx", Some("ok\nx"))]),
        ];
        for &(source_text, expected) in cases {
            let source = Source::from_str(source_text, source_type, &allocator);
            let expr = source.parse_expression().unwrap();
            let Expression::TaggedTemplateExpression(tagged) = expr else {
                panic!("{source_text:?}")
            };
            let values = tagged
                .quasi
                .quasis
                .iter()
                .map(|quasi| {
                    let cooked = quasi.value.cooked.map(|cooked| cooked.as_str().unwrap());
                    (quasi.value.raw.as_str(), cooked)
                })
                .collect::<Vec<_>>();
            assert_eq!(values, expected, "{source_text:?}");
        }
    }

    #[test]
    fn directives() {
        let allocator = Allocator::default();
        let source_type = SourceType::default();
        let sources = [
            ("import x from 'foo'; 'use strict';", 2),
            ("export {x} from 'foo'; 'use strict';", 2),
            (";'use strict';", 2),
            ("('use strict'); 'use strict';", 2),
        ];
        for preserve_parens in [true, false] {
            for (source_text, body_length) in sources {
                let source = Source::from_str(source_text, source_type, &allocator);
                let ret = source.parse_with_options(ParseOptions {
                    preserve_parens,
                    ..ParseOptions::default()
                });
                assert!(ret.program.directives.is_empty(), "{source_text}");
                assert_eq!(ret.program.body.len(), body_length, "{source_text}");
            }
        }
    }

    #[test]
    fn whitespace_beyond_ecmascript() {
        let allocator = Allocator::default();
        for source_type in [SourceType::mjs(), SourceType::ts()] {
            for wide in [false, true] {
                let source =
                    Source::from_str("var\u{85}x;\nvar\u{200B}y;", source_type, &allocator);
                let ret = source.parse_with_options(ParseOptions {
                    whitespace_beyond_ecmascript: wide,
                    ..ParseOptions::default()
                });
                assert_eq!(
                    ret.diagnostics.is_empty(),
                    wide,
                    "{source_type:?}: {:?}",
                    ret.diagnostics
                );
                let expected: &[Span] =
                    if wide { &[Span::new(3, 5), Span::new(11, 14)] } else { &[] };
                assert_eq!(&*ret.irregular_whitespaces, expected, "{source_type:?}");
            }
        }
    }

    /// A label is a bare identifier, also when the parentheses are not preserved.
    #[test]
    fn parenthesized_label() {
        let allocator = Allocator::default();
        for preserve_parens in [true, false] {
            let options = ParseOptions { preserve_parens, ..ParseOptions::default() };
            let ret = Source::from_str("x: /* comment */ y:;", SourceType::default(), &allocator)
                .parse_with_options(options);
            assert!(ret.diagnostics.is_empty(), "preserve_parens={preserve_parens}");
            let Some(Statement::LabeledStatement(outer)) = ret.program.body.first() else {
                panic!("preserve_parens={preserve_parens}");
            };
            assert!(
                matches!(outer.body, Statement::LabeledStatement(_)),
                "preserve_parens={preserve_parens}"
            );

            for source in ["(x):;", "((x)):;", "x: (y):;"] {
                let ret = Source::from_str(source, SourceType::default(), &allocator)
                    .parse_with_options(options);
                assert_eq!(ret.diagnostics.len(), 1, "{source}, preserve_parens={preserve_parens}");
            }
        }
    }

    #[test]
    fn v8_intrinsics() {
        let allocator = Allocator::default();
        let source_type = SourceType::default();
        {
            let source_text = "%DebugPrint('Raging against the Dying Light')";
            let source = Source::from_str(source_text, source_type, &allocator);
            let opts = ParseOptions { allow_v8_intrinsics: true, ..ParseOptions::default() };
            let ret = source.parse_with_options(opts);
            assert!(ret.diagnostics.is_empty());

            if let Some(Statement::ExpressionStatement(expr_stmt)) = ret.program.body.first() {
                if let Expression::V8IntrinsicExpression(expr) = &expr_stmt.expression {
                    assert_eq!(expr.span().source_text(source_text), source_text);
                } else {
                    panic!("Expected V8IntrinsicExpression");
                }
            } else {
                panic!("Expected ExpressionStatement");
            }
        }
        {
            let source_text = "%DebugPrint(...illegalSpread)";
            let source = Source::from_str(source_text, source_type, &allocator);
            let opts = ParseOptions { allow_v8_intrinsics: true, ..ParseOptions::default() };
            let ret = source.parse_with_options(opts);
            assert_eq!(ret.diagnostics.len(), 1);
            assert_eq!(
                ret.diagnostics[0].to_string(),
                "V8 runtime calls cannot have spread elements as arguments"
            );
        }
        {
            let source_text = "%DebugPrint('~~')";
            let ret = Source::from_str(source_text, source_type, &allocator).parse();
            assert_eq!(ret.diagnostics.len(), 1);
            assert_eq!(ret.diagnostics[0].to_string(), "Unexpected token");
        }
        {
            // https://github.com/oxc-project/oxc/issues/12121
            let source_text = "interface Props extends %enuProps {}";
            let source_type = SourceType::default().with_typescript(true);
            let source = Source::from_str(source_text, source_type, &allocator);
            // Should not panic whether `allow_v8_intrinsics` is set or not.
            let opts = ParseOptions { allow_v8_intrinsics: true, ..ParseOptions::default() };
            let ret = source.parse_with_options(opts);
            assert_eq!(ret.diagnostics.len(), 1);
            let ret = Source::from_str(source_text, source_type, &allocator).parse();
            assert_eq!(ret.diagnostics.len(), 1);
        }
    }

    #[test]
    fn comments() {
        let allocator = Allocator::default();
        let source_type = SourceType::default().with_typescript(true);
        let sources = [
            ("// line comment", CommentKind::Line),
            ("/* line comment */", CommentKind::SingleLineBlock),
            (
                "type Foo = ( /* Require properties which are not generated automatically. */ 'bar')",
                CommentKind::SingleLineBlock,
            ),
        ];
        for (source_text, kind) in sources {
            let ret = Source::from_str(source_text, source_type, &allocator).parse();
            let comments = &ret.program.comments;
            assert_eq!(comments.len(), 1, "{source_text}");
            assert_eq!(comments.first().unwrap().kind, kind, "{source_text}");
        }
    }

    #[test]
    fn hashbang() {
        let allocator = Allocator::default();
        let source_type = SourceType::default();
        let source_text = "#!/usr/bin/node\n;";
        let ret = Source::from_str(source_text, source_type, &allocator).parse();
        assert_eq!(ret.program.hashbang.unwrap().value.as_str(), "/usr/bin/node");
    }

    #[test]
    fn unambiguous() {
        let allocator = Allocator::default();
        let source_type = SourceType::unambiguous();
        assert!(source_type.is_unambiguous());
        let sources = ["import x from 'foo';", "export {x} from 'foo';", "import.meta"];
        for source_text in sources {
            let ret = Source::from_str(source_text, source_type, &allocator).parse();
            assert!(ret.program.source_type.is_module());
        }

        let sources = ["", "import('foo')"];
        for source_text in sources {
            let ret = Source::from_str(source_text, source_type, &allocator).parse();
            assert!(ret.program.source_type.is_script());
        }
    }

    #[test]
    fn source_parse() {
        let allocator = Allocator::default();
        let source_text = "let x = (1);";

        // `parse`
        let ret = Source::from_str(source_text, SourceType::mjs(), &allocator).parse();
        assert!(!ret.fatal_error);
        assert!(ret.diagnostics.is_empty());
        assert_eq!(ret.program.body.len(), 1);
        assert_eq!(ret.program.source_text, source_text);
        assert!(ret.tokens.is_empty());

        // `parse_with_options`
        let has_parens = |options: ParseOptions| {
            let source = Source::from_str(source_text, SourceType::mjs(), &allocator);
            let ret = source.parse_with_options(options);
            assert!(ret.diagnostics.is_empty());
            let Statement::VariableDeclaration(decl) = &ret.program.body[0] else { panic!() };
            matches!(decl.declarations[0].init, Some(Expression::ParenthesizedExpression(_)))
        };
        assert!(has_parens(ParseOptions { preserve_parens: true, ..ParseOptions::default() }));
        assert!(!has_parens(ParseOptions { preserve_parens: false, ..ParseOptions::default() }));

        // `parse_with_config`
        let token_count = |config: RuntimeParserConfig| {
            let source = Source::from_str(source_text, SourceType::mjs(), &allocator);
            let ret = source.parse_with_config(ParseOptions::default(), config);
            assert!(ret.diagnostics.is_empty());
            ret.tokens.len()
        };
        assert_eq!(token_count(RuntimeParserConfig::new(false)), 0);
        assert_eq!(token_count(RuntimeParserConfig::new(true)), 7);

        let source = Source::from_str(source_text, SourceType::mjs(), &allocator);
        let ret = source.parse_with_config(ParseOptions::default(), TokensParserConfig);
        assert_eq!(ret.tokens.len(), 7);
    }

    #[test]
    fn source_parse_expression() {
        let allocator = Allocator::default();
        let source_text = "(1 + 2)";

        // `parse_expression`
        let source = Source::from_str(source_text, SourceType::mjs(), &allocator);
        assert!(matches!(source.parse_expression(), Ok(Expression::ParenthesizedExpression(_))));

        // `parse_expression_with_options`
        let source = Source::from_str(source_text, SourceType::mjs(), &allocator);
        let options = ParseOptions { preserve_parens: false, ..ParseOptions::default() };
        let expr = source.parse_expression_with_options(options);
        assert!(matches!(expr, Ok(Expression::BinaryExpression(_))));

        // `parse_expression_with_config`
        for config in [RuntimeParserConfig::new(false), RuntimeParserConfig::new(true)] {
            let source = Source::from_str(source_text, SourceType::mjs(), &allocator);
            let expr = source.parse_expression_with_config(ParseOptions::default(), config);
            assert!(matches!(expr, Ok(Expression::ParenthesizedExpression(_))));
        }

        // Syntax error
        let source = Source::from_str("1 +", SourceType::mjs(), &allocator);
        assert!(source.parse_expression().is_err());
    }

    #[test]
    fn source_from_bytes_parse() {
        let allocator = Allocator::default();

        // Valid UTF-8
        let source_text = "let x = '日本語';";
        let source = Source::from_bytes(source_text.as_bytes(), SourceType::mjs(), &allocator);
        let ret = source.parse();
        assert!(!ret.fatal_error);
        assert!(ret.diagnostics.is_empty());
        assert_eq!(ret.program.body.len(), 1);
        assert_eq!(ret.program.source_text, source_text);

        // Invalid UTF-8
        for source_type in [SourceType::mjs(), SourceType::cjs(), SourceType::unambiguous()] {
            let source = Source::from_bytes(b"let x = '\xFF';", source_type, &allocator);
            let ret = source.parse();
            assert!(ret.fatal_error);
            assert!(ret.program.is_empty());
            assert_eq!(ret.program.source_text, "");
            assert_eq!(ret.program.source_type.is_module(), source_type.is_module());
            assert!(!ret.program.source_type.is_unambiguous());
            assert!(ret.tokens.is_empty());
            assert_eq!(ret.diagnostics.len(), 1);
            assert_eq!(ret.diagnostics[0].to_string(), "File appears to be binary.");
        }
    }

    #[test]
    fn source_from_bytes_parse_expression() {
        let allocator = Allocator::default();
        let parse = |bytes: &[u8]| {
            Source::from_bytes(bytes, SourceType::mjs(), &allocator).parse_expression()
        };

        // Valid UTF-8
        assert!(matches!(parse("'日本語'".as_bytes()), Ok(Expression::StringLiteral(_))));

        // Invalid UTF-8
        let diagnostics = parse(b"'\xFF'").err().unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].to_string(), "File appears to be binary.");
    }

    /// Get the `start` and `end` offsets of the 1st occurrence of `section` in `source_text`.
    fn section_offsets(source_text: &str, section: &str) -> (usize, usize) {
        let start = source_text.find(section).unwrap();
        (start, start + section.len())
    }

    /// `Source::parse_section` parses only the section, and leaves the source unaltered.
    #[test]
    fn source_parse_section() {
        let allocator = Allocator::default();

        // The lexer must not read on into what follows a section.
        // If it did, 1st section would end with identifier `foobar` and a comment,
        // and 2nd with an unterminated string.
        let source_text =
            "<script>let x = foo</script>bar // <script lang='ts'>let y: T = 'qux</script>'";
        let mut source = Source::from_str(source_text, SourceType::mjs(), &allocator);

        let (start, end) = section_offsets(source_text, "let x = foo");
        let ret1 = source.parse_section(SourceType::mjs(), start, end);
        assert!(!ret1.fatal_error);
        assert!(ret1.diagnostics.is_empty());
        assert_eq!(ret1.program.source_text, "let x = foo");
        assert_eq!(ret1.program.body.len(), 1);
        assert_eq!(ret1.program.span.end, 11);
        assert!(ret1.program.comments.is_empty());
        assert!(ret1.program.source_type.is_javascript());
        assert_eq!(source.as_bytes(), source_text.as_bytes());

        let (start, end) = section_offsets(source_text, "let y: T = 'qux");
        let options = ParseOptions { preserve_parens: false, ..ParseOptions::default() };
        let ret2 = source.parse_section_with_options(SourceType::ts(), start, end, options);
        assert!(ret2.fatal_error);
        assert_eq!(ret2.diagnostics.len(), 1);
        assert_eq!(ret2.diagnostics[0].to_string(), "Unterminated string");
        assert_eq!(ret2.program.source_text, "let y: T = 'qux");
        assert!(ret2.program.source_type.is_typescript());
        assert_eq!(source.as_bytes(), source_text.as_bytes());

        // Source text of the sections is within the `Source`, not a copy
        let source_text_in_arena = source.into_str().unwrap();
        assert_eq!(source_text_in_arena, source_text);
        let range = source_text_in_arena.as_bytes().as_ptr_range();
        assert!(range.contains(&ret1.program.source_text.as_ptr()));
        assert!(range.contains(&ret2.program.source_text.as_ptr()));
        assert_eq!(ret1.program.source_text, "let x = foo");
    }

    /// `Source::parse_section` handles sections at the start and end of the source,
    /// empty sections, and a section which is the whole source.
    #[test]
    fn source_parse_section_bounds() {
        let allocator = Allocator::default();
        let source_text = "a;b;c";
        let len = source_text.len();

        for (start, end, expected) in
            [(0, 2, "a;"), (2, 2, ""), (2, 4, "b;"), (4, len, "c"), (len, len, "")]
        {
            let mut source = Source::from_str(source_text, SourceType::mjs(), &allocator);
            let ret = source.parse_section(SourceType::mjs(), start, end);
            assert!(ret.diagnostics.is_empty());
            assert_eq!(ret.program.source_text, expected);
            assert_eq!(ret.program.body.len(), usize::from(!expected.is_empty()));
            assert_eq!(source.as_bytes(), source_text.as_bytes());
        }

        // All sections of 1 source, in order. 2 sections can share a boundary.
        let mut source = Source::from_str(source_text, SourceType::mjs(), &allocator);
        for (start, end, expected) in [(0, 2, "a;"), (2, 4, "b;"), (4, 4, ""), (4, len, "c")] {
            let ret = source.parse_section(SourceType::mjs(), start, end);
            assert!(ret.diagnostics.is_empty());
            assert_eq!(ret.program.source_text, expected);
        }
        assert_eq!(source.into_str(), Ok(source_text));

        // Whole source, followed by parsing the `Source` itself
        let mut source = Source::from_str(source_text, SourceType::mjs(), &allocator);
        let ret = source.parse_section(SourceType::mjs(), 0, len);
        assert_eq!(ret.program.body.len(), 3);
        let ret = source.parse();
        assert_eq!(ret.program.body.len(), 3);
        assert_eq!(ret.program.source_text, source_text);

        // Section longer than the padding, followed by more than the padding
        let section = format!("x = [{}];", "1,".repeat(Source::PADDING * 2));
        let source_text = format!("{}{section}{}", "(".repeat(100), ")".repeat(100));
        let mut source = Source::from_str(&source_text, SourceType::mjs(), &allocator);
        let ret = source.parse_section(SourceType::mjs(), 100, 100 + section.len());
        assert!(ret.diagnostics.is_empty());
        assert_eq!(ret.program.source_text, section);
        assert_eq!(source.into_str(), Ok(source_text.as_str()));
    }

    /// `Source::parse_section` only requires the section itself to be valid UTF-8.
    #[test]
    fn source_parse_section_utf8() {
        let allocator = Allocator::default();

        // Source which is known to be valid UTF-8. Section on character boundaries.
        let source_text = "日本語;'日本語';日本語";
        let (start, end) = section_offsets(source_text, "'日本語';");
        let mut source = Source::from_str(source_text, SourceType::mjs(), &allocator);
        let ret = source.parse_section(SourceType::mjs(), start, end);
        assert!(ret.diagnostics.is_empty());
        assert_eq!(ret.program.source_text, "'日本語';");

        // Same source, but section starts or ends in the middle of a character
        for (start, end) in [(start - 2, end), (start, end + 1), (start + 2, end)] {
            let mut source = Source::from_str(source_text, SourceType::mjs(), &allocator);
            let ret = source.parse_section(SourceType::mjs(), start, end);
            assert!(ret.fatal_error);
            assert_eq!(ret.program.source_text, "");
            assert_eq!(ret.diagnostics.len(), 1);
            assert_eq!(ret.diagnostics[0].to_string(), "File appears to be binary.");
            assert_eq!(source.as_bytes(), source_text.as_bytes());
        }

        // Source which is not valid UTF-8, but the section is
        let source_bytes = b"\xFF;'abc';\xFF";
        let mut source = Source::from_bytes(source_bytes, SourceType::mjs(), &allocator);
        let ret = source.parse_section(SourceType::mjs(), 2, 8);
        assert!(ret.diagnostics.is_empty());
        assert_eq!(ret.program.source_text, "'abc';");
        assert_eq!(source.as_bytes(), source_bytes);
        assert!(source.into_str().is_err());

        // Source which is not valid UTF-8, and nor is the section
        let mut source = Source::from_bytes(source_bytes, SourceType::mjs(), &allocator);
        let ret = source.parse_section(SourceType::mjs(), 2, source_bytes.len());
        assert!(ret.fatal_error);
        assert_eq!(ret.diagnostics.len(), 1);
        assert_eq!(ret.diagnostics[0].to_string(), "File appears to be binary.");
    }

    /// `Source::parse_section` panics if section ends before it starts.
    #[test]
    #[should_panic(expected = "Section is out of bounds")]
    fn source_parse_section_start_after_end() {
        let allocator = Allocator::default();
        let mut source = Source::from_str("a;b;c", SourceType::mjs(), &allocator);
        source.parse_section(SourceType::mjs(), 3, 2);
    }

    /// `Source::parse_section` panics if section ends after end of the source.
    #[test]
    #[should_panic(expected = "Section is out of bounds")]
    fn source_parse_section_end_out_of_bounds() {
        let allocator = Allocator::default();
        let mut source = Source::from_str("a;b;c", SourceType::mjs(), &allocator);
        source.parse_section(SourceType::mjs(), 2, 6);
    }

    /// `Source::parse_section` panics if section starts before the end of the previous section.
    #[test]
    #[should_panic(expected = "Section overlaps a section which is already parsed")]
    fn source_parse_section_overlap() {
        let allocator = Allocator::default();
        let mut source = Source::from_str("a;b;c", SourceType::mjs(), &allocator);
        source.parse_section(SourceType::mjs(), 2, 4);
        source.parse_section(SourceType::mjs(), 3, 5);
    }

    /// `Parser` parses the source text in place, without copying it.
    #[test]
    fn parser_new_does_not_copy_source_text() {
        let allocator = Allocator::default();
        let source_text = "let x = 1;";
        #[expect(clippy::disallowed_methods)]
        let ret = Parser::new(&allocator, source_text, SourceType::mjs()).parse();
        assert_eq!(ret.program.source_text, source_text);
        assert_eq!(ret.program.source_text.as_ptr(), source_text.as_ptr());
    }

    /// `Parser` passes its options and config on to the parser.
    #[test]
    fn parser_options_and_config() {
        let allocator = Allocator::default();
        let options = ParseOptions { preserve_parens: false, ..ParseOptions::default() };

        #[expect(clippy::disallowed_methods)]
        let ret = Parser::new(&allocator, "(x);", SourceType::mjs())
            .with_options(options)
            .with_config(config::TokensParserConfig)
            .parse();
        assert!(ret.diagnostics.is_empty());
        let Statement::ExpressionStatement(stmt) = &ret.program.body[0] else { unreachable!() };
        assert!(matches!(stmt.expression, Expression::Identifier(_)));
        assert!(!ret.tokens.is_empty());

        #[expect(clippy::disallowed_methods)]
        let expr = Parser::new(&allocator, "(x)", SourceType::mjs())
            .with_options(options)
            .with_config(config::TokensParserConfig)
            .parse_expression()
            .unwrap();
        assert!(matches!(expr, Expression::Identifier(_)));
    }

    #[test]
    fn binary_file() {
        let allocator = Allocator::default();
        let source_type = SourceType::default();

        // U+FFFD as a standalone token — file appears to be binary
        let ret = Source::from_str("\u{FFFD}", source_type, &allocator).parse();
        assert!(ret.program.is_empty());
        assert_eq!(ret.diagnostics.len(), 1);
        assert_eq!(ret.diagnostics[0].to_string(), "File appears to be binary.");

        // U+FFFD inside string literals — should parse fine
        let ret = Source::from_str("\"oops \u{FFFD} oops\";", source_type, &allocator).parse();
        assert!(!ret.program.is_empty());
        assert!(ret.diagnostics.is_empty());
    }

    #[test]
    fn memory_leak() {
        let allocator = Allocator::default();
        let source_type = SourceType::default();
        let sources = ["2n", ";'1234567890123456789012345678901234567890'"];
        for source_text in sources {
            let ret = Source::from_str(source_text, source_type, &allocator).parse();
            assert!(!ret.program.body.is_empty());
        }
    }

    /// Create a [`Source`] which is `len` bytes long, directly in `allocator`'s arena.
    ///
    /// It starts with `head`, ends with `foot`, and every byte in between is `fill`.
    ///
    /// Returns the `Source`, and a pointer to the start of its bytes.
    ///
    /// This is much faster than building a `String` that long, and copying it into the arena.
    //
    // `cfg`s match the tests which use this: `overlong_source` and `legal_length_source`
    #[cfg(any(target_pointer_width = "64", not(debug_assertions)))]
    #[cfg(not(miri))]
    fn filled_source<'a>(
        len: usize,
        fill: u8,
        head: &str,
        foot: &str,
        allocator: &'a Allocator,
    ) -> (Source<'a>, NonNull<u8>) {
        assert!(fill.is_ascii());
        assert!(head.len() + foot.len() <= len);

        let layout = Layout::from_size_align(len + Source::PADDING, Source::ALIGNMENT).unwrap();
        let ptr = allocator.alloc_layout(layout);

        // SAFETY: `ptr` points to an allocation of `len + PADDING` bytes.
        // `head.len() + foot.len() <= len`, so all these writes are within its first `len` bytes.
        unsafe {
            ptr.write_bytes(fill, len);
            let head_ptr = NonNull::from(head.as_bytes()).cast::<u8>();
            ptr.copy_from_nonoverlapping(head_ptr, head.len());
            let foot_ptr = NonNull::from(foot.as_bytes()).cast::<u8>();
            ptr.add(len - foot.len()).copy_from_nonoverlapping(foot_ptr, foot.len());
        }

        // SAFETY:
        // - `ptr` points to a new allocation of `len + PADDING` bytes in `allocator`'s arena.
        //   No reference to it exists.
        // - The first `len` bytes were initialized just above.
        // - They are `head`, then ASCII bytes, then `foot`, which together are valid UTF-8.
        // - `ptr` is aligned on `Source::ALIGNMENT`, so there are no bytes before it
        //   which must be readable.
        let source =
            unsafe { Source::from_raw_parts(ptr, len, true, SourceType::default(), allocator) };

        (source, ptr)
    }

    // Source with length MAX_LEN + 1 fails to parse.
    // Skip this test on 32-bit systems as impossible to allocate a source longer than `isize::MAX`.
    // Also skip running under Miri since it takes so long.
    #[cfg(target_pointer_width = "64")]
    #[cfg(not(miri))]
    #[test]
    fn overlong_source() {
        const LEN: usize = MAX_LEN + 1;

        // Create long source (MAX_LEN + 1 bytes)
        let allocator = Allocator::default();
        let (source, ptr) = filled_source(LEN, 0, "", "", &allocator);

        // Attempt to parse the source as a program - parsing should fail
        let ret = source.parse();

        assert!(ret.program.is_empty());
        assert!(ret.fatal_error);
        assert_eq!(ret.diagnostics.len(), 1);
        assert_eq!(ret.diagnostics.first().unwrap().to_string(), MAX_LEN_ERROR);

        drop(ret);

        // Create a 2nd `Source` from the same bytes, to avoid allocating and filling another 4 GiB.
        // SAFETY: `ptr` and `LEN` are the same as the 1st `Source` was created from.
        // The 1st `Source` has been consumed, and the `ParserReturn` it produced was dropped above,
        // so no reference to the bytes exists.
        // `allocator` has not been reset, so the bytes are still valid.
        let source =
            unsafe { Source::from_raw_parts(ptr, LEN, true, SourceType::default(), &allocator) };

        // Attempt to parse the source as an expression - parsing should fail
        let ret = source.parse_expression();

        assert!(ret.is_err());
        let diagnostics = ret.err().unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics.first().unwrap().to_string(), MAX_LEN_ERROR);
    }

    // Source with length `MAX_LEN` parses OK.
    // This test takes over 1 minute on an M1 Macbook Pro unless compiled in release mode.
    // `not(debug_assertions)` is a proxy for detecting release mode.
    // Also skip running under Miri since it takes so long.
    #[cfg(not(debug_assertions))]
    #[cfg(not(miri))]
    #[test]
    fn legal_length_source() {
        // Build a source MAX_LEN bytes long which doesn't take too long to parse
        let allocator = Allocator::default();
        let (source, ptr) = filled_source(MAX_LEN, b'x', "x(/*", "*/)", &allocator);
        assert_eq!(source.len(), MAX_LEN);

        // Parse as a program
        let ret = source.parse();
        assert!(!ret.fatal_error);
        assert!(ret.diagnostics.is_empty());
        assert_eq!(ret.program.body.len(), 1);
        drop(ret);

        // Create a 2nd `Source` from the same bytes, to avoid allocating and filling another 4 GiB.
        // SAFETY: `ptr` and `MAX_LEN` are the same as the 1st `Source` was created from.
        // The 1st `Source` has been consumed, and the `ParserReturn` it produced was dropped above,
        // so no reference to the bytes exists.
        // `allocator` has not been reset, so the bytes are still valid.
        let source = unsafe {
            Source::from_raw_parts(ptr, MAX_LEN, true, SourceType::default(), &allocator)
        };

        // Parse as an expression
        let ret = source.parse_expression();
        assert!(ret.is_ok());
        let expr = ret.ok().unwrap();
        assert!(matches!(expr, Expression::CallExpression(_)));
    }

    // Where the lexer cannot lex any further it emits `Undetermined`, and no `Eof` follows.
    // That final token ends the input just as `Eof` does, so it is discarded, and discarding it
    // must not take the real token before it with it.
    #[test]
    fn tokens_when_lexing_ends_in_error() {
        let allocator = Allocator::default();
        let source = Source::from_str("foo();\n'unterminated", SourceType::default(), &allocator);
        let ret = source.parse_with_config(ParseOptions::default(), config::TokensParserConfig);

        assert!(!ret.fatal_error);
        assert_eq!(ret.diagnostics.len(), 1);
        assert_eq!(ret.diagnostics.first().unwrap().to_string(), "Unterminated string");

        let tokens = ret
            .tokens
            .iter()
            .map(|token| (token.kind(), token.start(), token.end()))
            .collect::<Vec<_>>();
        assert_eq!(
            tokens,
            [
                (Kind::Ident, 0, 3),
                (Kind::LParen, 3, 4),
                (Kind::RParen, 4, 5),
                (Kind::Semicolon, 5, 6),
            ]
        );
    }

    #[test]
    fn tokens_after_unambiguous_await_reparse() {
        for source_text in [
            "await /x/u; export {};",
            // Reparsing merges `/a/`, but splits `/b/g`, increasing the token count.
            "await /a/ /b/g; export {};",
            "before(); await /a/ /b/g; between(); await /x/u; export {}; tail();",
            "before(); await /x/u; after(); export {}; tail();",
            "before(); await /x/u; between(); await /y/g; export {}; tail();",
            "await /x/u\nawait /y/g\nexport {};",
            "await\nawait /x/u; export {};",
            "before(); await\nawait /x/u; between(); await\nawait /y/g; export {}; tail();",
            "const x = await /x/u; between(); const y = await /y/g; export {};",
            "/before/.test(await /x/u); /after/.test('after'); export {};",
            "await /x/u, import.meta;",
            "#!/usr/bin/env node\n'use strict';\nawait /* regexp */ /x/u; export {};",
            "export {}; await /x/u;",
        ] {
            let allocator = Allocator::default();
            let parse = |source_type| {
                let source = Source::from_str(source_text, source_type, &allocator);
                source.parse_with_config(ParseOptions::default(), config::TokensParserConfig)
            };
            let unambiguous = parse(SourceType::unambiguous());
            let module = parse(SourceType::mjs());
            assert_eq!(unambiguous.tokens.as_slice(), module.tokens.as_slice(), "{source_text}");
        }
    }

    // A fatal error fast-forwards the lexer to end of file. Re-lexing the `}` of a template
    // substitution after that would derive a token position from the moved cursor, and so
    // overwrite an unrelated token in the collected stream.
    #[test]
    fn tokens_when_template_substitution_fails() {
        let allocator = Allocator::default();
        let source = Source::from_str("`${}`", SourceType::default(), &allocator);
        let ret = source.parse_with_config(ParseOptions::default(), config::TokensParserConfig);

        assert!(ret.fatal_error);
        let tokens = ret
            .tokens
            .iter()
            .map(|token| (token.kind(), token.start(), token.end()))
            .collect::<Vec<_>>();
        assert_eq!(tokens, [(Kind::TemplateHead, 0, 3), (Kind::RCurly, 3, 4)]);
    }

    #[test]
    fn a_return_outside_a_function_is_reported_before_an_error_in_its_argument() {
        for source in ["return 1 2", "return )", "if (a) return 1 2", "{ return 1 2 }"] {
            let allocator = Allocator::default();
            let ret = Source::from_str(source, SourceType::mjs(), &allocator).parse();
            let first = ret.diagnostics.first().expect("an error");
            assert_eq!(first.code.number.as_deref(), Some("1108"), "{source}");
        }
    }
}
