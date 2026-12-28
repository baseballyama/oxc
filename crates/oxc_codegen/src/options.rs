use std::path::PathBuf;

use oxc_data_structures::code_buffer::{DEFAULT_INDENT_WIDTH, IndentChar};

/// Codegen Options.
#[derive(Debug, Clone)]
pub struct CodegenOptions {
    /// Use single quotes instead of double quotes.
    ///
    /// Default is `false`.
    pub single_quote: bool,

    /// Remove whitespace.
    ///
    /// Default is `false`.
    pub minify: bool,

    /// Escape non-ASCII characters in string literals, untagged template literals, regular
    /// expression literals and identifier names.
    ///
    /// Uses `\uXXXX` for characters up to U+FFFF and `\u{...}` for higher code points.
    /// Regular expressions use escaped UTF-16 surrogate pairs for higher code points instead;
    /// escaping changes the observable `RegExp.prototype.source` value.
    ///
    /// Code point escapes (`\u{...}`) require ES2015 or later; this option does not provide
    /// ES5-compatible output.
    ///
    /// Non-ASCII characters are left unescaped in tagged template quasis (whose raw text is
    /// observable), JSX names and text, JSX attribute strings, hashbangs and preserved comments.
    /// JavaScript expressions inside tagged templates and JSX are escaped normally.
    ///
    /// Default is `false`.
    pub ascii_only: bool,

    /// Escape `</script` as `<\/script` in string literals, template literals and comments, so
    /// that the output can be inlined in an HTML `<script>` element.
    ///
    /// Turning it off keeps the text of a template literal (also a tagged one, whose raw text is
    /// observable) as written.
    ///
    /// Default is `true`.
    pub escape_script_close_tag: bool,

    /// Print a numeric or BigInt literal as it is written in the source, and one without source
    /// text as `Number.prototype.toString` gives it, as Babel and esrap do, instead of the shortest
    /// form of its value (`0x10` and `1000`, not `16` and `1e3`).
    ///
    /// Default is `false`.
    pub numbers_as_written: bool,

    /// Print a directive as it is written in the source, quotes included, as esrap and
    /// TypeScript's emit do, instead of in the quote the printer prefers. A directive without
    /// source text prints as before.
    ///
    /// Default is `false`.
    pub directives_as_written: bool,

    /// Print each parenthesized expression the tree holds with its parentheses, as TypeScript's
    /// emit keeps them, instead of only those the precedence of its operands needs. The tree has
    /// them when it is parsed with `preserve_parens`. A string expression statement keeps its form,
    /// bare or in parentheses.
    ///
    /// Default is `false`.
    pub parentheses_as_written: bool,

    /// Place parentheses as esrap does, by its precedence table and not by the source: an operand
    /// of a member expression, a call, a tag or a superclass that the table ranks below calls
    /// prints in parentheses (`("a").length`, `(function () {})()`, `({}).x`), as does a unary or
    /// update expression that `await` applies to (`await (-x)`) and every sequence. A statement or
    /// arrow body that would open with `{`, `function` or `class` prints all in parentheses. The
    /// source's parentheses around a function (`pife`) do not print. A destructuring assignment
    /// target named as its key prints shorthand (`{ a = 1 } = o`), as esrap prints it.
    ///
    /// Default is `false`.
    pub esrap_precedence: bool,

    /// Print a space between a tagged template's tag and its template, as TypeScript's emit does.
    ///
    /// Default is `false`.
    pub space_before_template: bool,

    /// Map the source the way esrap does: only where a printed node starts or ends. A line no
    /// mapping reaches stays uncovered, a generated `if` maps its test, the `}` of a generated
    /// block maps where the last statement in it ends, and an expression maps its start at the
    /// first token it prints, past whitespace, comments and a parenthesis that wraps it.
    ///
    /// Default is `false`.
    pub source_map_nodes_only: bool,

    /// Print comments?
    ///
    /// At present, only some leading comments are preserved.
    ///
    /// Default is [CommentOptions::default].
    pub comments: CommentOptions,

    /// Enable sourcemap.
    ///
    /// The provided path sets the `source` field in the returned sourcemap.
    ///
    /// Default is `None` - no sourcemap is produced.
    pub source_map_path: Option<PathBuf>,

    /// Indentation character.
    ///
    /// Default is [`IndentChar::Tab`].
    pub indent_char: IndentChar,

    /// Number of characters per indentation level.
    ///
    /// Default is `1`.
    pub indent_width: usize,

    /// Initial indentation level for generated code.
    ///
    /// Default is `0`.
    pub initial_indent: u32,
}

impl Default for CodegenOptions {
    fn default() -> Self {
        Self {
            single_quote: false,
            minify: false,
            ascii_only: false,
            escape_script_close_tag: true,
            numbers_as_written: false,
            directives_as_written: false,
            parentheses_as_written: false,
            esrap_precedence: false,
            space_before_template: false,
            source_map_nodes_only: false,
            comments: CommentOptions::default(),
            source_map_path: None,
            indent_char: IndentChar::default(),
            indent_width: DEFAULT_INDENT_WIDTH,
            initial_indent: 0,
        }
    }
}

impl CodegenOptions {
    /// Minify whitespace and remove comments.
    pub fn minify() -> Self {
        Self {
            single_quote: false,
            minify: true,
            ascii_only: false,
            escape_script_close_tag: true,
            numbers_as_written: false,
            directives_as_written: false,
            parentheses_as_written: false,
            esrap_precedence: false,
            space_before_template: false,
            source_map_nodes_only: false,
            comments: CommentOptions::disabled(),
            source_map_path: None,
            indent_char: IndentChar::default(),
            indent_width: DEFAULT_INDENT_WIDTH,
            initial_indent: 0,
        }
    }

    #[inline]
    pub(crate) fn print_normal_comment(&self) -> bool {
        self.comments.normal
    }

    #[inline]
    pub(crate) fn print_legal_comment(&self) -> bool {
        self.comments.legal.is_inline()
    }

    #[inline]
    pub(crate) fn print_jsdoc_comment(&self) -> bool {
        self.comments.jsdoc
    }

    #[inline]
    pub(crate) fn print_annotation_comment(&self) -> bool {
        self.comments.annotation
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Comment Options
pub struct CommentOptions {
    /// Print normal comments that do not have special meanings.
    ///
    /// At present only statement level comments are printed.
    ///
    /// Default is `true`.
    pub normal: bool,

    /// Print jsdoc comments.
    ///
    /// * jsdoc: `/** jsdoc */`
    ///
    /// Default is `true`.
    pub jsdoc: bool,

    /// Print annotation comments.
    ///
    /// * pure: `/* #__PURE__ */` and `/* #__NO_SIDE_EFFECTS__ */`
    /// * webpack: `/* webpackChunkName */`
    /// * vite: `/* @vite-ignore */`
    /// * no inline: `/* @__NOINLINE__ */` and `/* #__NOINLINE__ */`
    /// * property key: `/* @__KEY__ */` and `/* #__KEY__ */`
    /// * coverage: `v8 ignore`, `c8 ignore`, `node:coverage`, `istanbul ignore`
    ///
    /// Default is `true`.
    pub annotation: bool,

    /// Print legal comments.
    ///
    /// * starts with `//!` or `/*!`.
    /// * contains `/* @license */` or `/* @preserve */`
    ///
    /// Default is [`LegalComment::Inline`].
    pub legal: LegalComment,
}

impl Default for CommentOptions {
    fn default() -> Self {
        Self { normal: true, jsdoc: true, annotation: true, legal: LegalComment::default() }
    }
}

impl CommentOptions {
    /// Disable Comments.
    pub fn disabled() -> Self {
        Self { normal: false, jsdoc: false, annotation: false, legal: LegalComment::None }
    }
}

/// Legal comment
///
/// <https://esbuild.github.io/api/#legal-comments>
#[derive(Debug, Clone, Eq, PartialEq, Default)]
pub enum LegalComment {
    /// Do not preserve any legal comments.
    None,
    /// Preserve all legal comments (default).
    #[default]
    Inline,
    /// Move all legal comments to the end of the file.
    Eof,
    /// Return all legal comments and link then to them with a comment to the provided string.
    Linked(String),
    /// Move all legal comments to a .LEGAL.txt file but to not link to them.
    External,
}

impl LegalComment {
    /// Is None.
    pub fn is_none(&self) -> bool {
        *self == Self::None
    }

    /// Is inline mode.
    pub fn is_inline(&self) -> bool {
        *self == Self::Inline
    }

    /// Is EOF mode.
    pub fn is_eof(&self) -> bool {
        *self == Self::Eof
    }
}
