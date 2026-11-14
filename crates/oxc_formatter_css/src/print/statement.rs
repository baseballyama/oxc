use cow_utils::CowUtils;
use oxc_css_parser::ast::{
    ComponentValue, Declaration, InterpolableIdent, QualifiedRule, SimpleBlock, Statement,
    UnknownQualifiedRule,
};

use oxc_css_parser::token::{TokenData as Token, TokenWithSpanData as Lexed};
use oxc_span::Span;

use oxc_formatter_core::{
    SourceText, arena_cow_str,
    builders::{
        block_indent, dedent, hard_line_break, if_group_breaks, indent, space, text, token,
    },
    write,
};

use crate::{
    comments::{
        Gap, breaks_after, classify_gap, flush_trailing_inside_comments, is_suppression_comment,
        last_line_has_inline_comment, write_comments, write_statement_separator,
        write_trailing_same_line_comments,
    },
    format::to_span,
    print::{
        CssFormatter, at_rule, block_comment_end, format_with, has_comments_between, is_glued,
        less, postcss_simple_vars, scss, selector,
        value::{self, ValueContext},
        write_maybe_lowercase,
    },
};

/// End offset of a statement, extended over a trailing semicolon
/// (oxc-css-parser's spans exclude it; postcss's `locEnd` includes it,
/// and blank-line detection counts from after the `;`).
pub(super) fn stmt_end(stmt: &Statement<'_>, f: &CssFormatter<'_, '_>) -> u32 {
    end_with_semicolon(stmt.span().end, f)
}

/// Extends `end` over any whitespace, comments and a final `;` in the source.
///
/// NOTE: `oxc-css-parser` records no `;` span, so this scans the source.
/// Recording it in the parser would retire the scan (the comments are in the comment store too).
/// End of an at-rule's params region: the block start, or (without a block) the span end,
/// extended over a trailing `;` and shrunk back so the `;` itself stays outside the region.
pub(super) fn params_region_end<'a>(
    block: Option<&SimpleBlock<'a>>,
    span_end: u32,
    f: &CssFormatter<'_, 'a>,
) -> u32 {
    block.map_or_else(
        || {
            let with_semi = end_with_semicolon(span_end, f);
            if with_semi > span_end { with_semi - 1 } else { span_end }
        },
        |block| block.span.start,
    )
}

pub(super) fn end_with_semicolon(end: u32, f: &CssFormatter<'_, '_>) -> u32 {
    let source = f.context().source_text();
    let bytes = source.as_bytes();
    let mut i = end as usize;
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        // Skip a block comment between the statement and its `;`
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i = block_comment_end(&source, i);
            continue;
        }
        break;
    }
    if i < bytes.len() && bytes[i] == b';' { u32::try_from(i + 1).unwrap_or(end) } else { end }
}

/// Emits `statements` separated by hard lines, preserving at most one blank line
/// between consecutive statements, flushing comments at their source positions.
/// Trailing same-line comments are only claimed when they end before `upper`
/// (a block's closing `}`), so inline rules don't steal comments that belong
/// to the parent. Pass `u32::MAX` at the stylesheet root.
/// `style_attribute`: the statements are an HTML `style` attribute's own, sharing a line when they fit.
///
/// Mirrors Prettier's `printSequence`.
pub(super) fn write_statement_sequence_bounded<'a>(
    statements: &[Statement<'a>],
    upper: u32,
    style_attribute: bool,
    f: &mut CssFormatter<'_, 'a>,
) {
    let source = f.context().source_text();
    // postcss "swallow": a `;`-less placeholder statement absorbs the following
    // statements as a verbatim prelude until a source `;` ends it,
    // so prettier does NOT add a `;` to a declaration that lands in that run
    // (`${m}\ncolor: red` -> no `;`, but `${m}\ncolor: red;\nx: 1` -> `x: 1;`).
    // Track that run so swallowed declarations keep a source-driven `;`.
    let mut swallowed = false;
    for (i, stmt) in statements.iter().enumerate() {
        let start = stmt.span().start;
        if i > 0 {
            let prev_end = stmt_end(&statements[i - 1], f);
            // Trailing comment on the same line as the previous statement
            // (but not one that sits after the NEXT statement on that line).
            write_trailing_same_line_comments(prev_end, upper.min(start), f);
            // The gap considered is from the end of the previous statement to the
            // next printed position (comment or stmt).
            let next_start =
                f.context().comments().peek().map_or(start, |c| c.span.start.min(start));
            let gap = classify_gap(source.bytes_range(prev_end, next_start));
            // A `;`-less css-in-js placeholder keeps whether whitespace follows it (none / space / newline):
            // its content is unknown, so `${a}${b}` may be one token (as Prettier does).
            // Other statements always start on a new line.
            if matches!(statements[i - 1], Statement::Placeholder(_)) && gap == Gap::None {
                if prev_end < next_start {
                    write!(f, space());
                }
            } else {
                write_statement_separator(gap, style_attribute, f);
            }
        }

        let leading = f.context().comments().take_before(start);
        let is_suppressed = leading.last().is_some_and(|&c| is_suppression_comment(source, c));
        if let Some(last) = leading.last() {
            write_comments(leading, style_attribute, f);
            let gap = classify_gap(source.bytes_range(last.span.end, start));
            write_statement_separator(gap, style_attribute, f);
        }
        let end = stmt_end(stmt, f);
        // `stmt_end` already consumes a trailing `;`,
        // so a source `;` is present exactly when it advanced past the raw statement span.
        let has_source_semicolon = end > stmt.span().end;
        if is_suppressed {
            write!(f, text(source.slice_range(start, end)));
        } else if swallowed && let Statement::Declaration(decl) = stmt {
            // Inside a swallowed run: keep the source `;` instead of forcing one
            write_declaration(decl, f);
            if has_source_semicolon {
                write!(f, ";");
            }
        } else if style_attribute
            && i + 1 == statements.len()
            && let Statement::Declaration(decl) = stmt
        {
            // The last declaration's `;` only when the attribute breaks
            write_declaration(decl, f);
            write!(f, if_group_breaks(&token(";")));
        } else {
            write_statement(stmt, f);
        }
        // A `;`-less placeholder opens a swallowed run; any source `;` closes it
        swallowed = if has_source_semicolon {
            false
        } else {
            swallowed || matches!(stmt, Statement::Placeholder(_))
        };
        // A suppressed statement printed its comments verbatim; any other comment left here is LOST:
        // a position the statement printer does not claim (verbatim paths drain their own)
        let unclaimed = f.context().comments().take_before(end);
        debug_assert!(
            is_suppressed || unclaimed.is_empty(),
            "unclaimed comment dropped: {:?}",
            unclaimed.iter().map(|c| source.text_for(&c.span)).collect::<Vec<_>>()
        );
    }
    if let Some(last) = statements.last() {
        write_trailing_same_line_comments(stmt_end(last, f), upper, f);
    }
}

/// Dispatch a single statement.
pub(super) fn write_statement<'a>(stmt: &Statement<'a>, f: &mut CssFormatter<'_, 'a>) {
    match stmt {
        Statement::QualifiedRule(rule) => write_qualified_rule(rule, f),
        Statement::UnknownQualifiedRule(rule) => write_unknown_qualified_rule(rule, f),
        Statement::Declaration(decl) => {
            write_declaration(decl, f);
            if decl.name.has_placeholder() {
                // A css-in-js `${foo}: ${bar}` declaration keeps the source `;`
                // (Prettier preserves it: `${foo}: ${bar};` vs `${foo}: ${bar}`).
                let end = decl.span().end;
                if end_with_semicolon(end, f) > end {
                    write!(f, ";");
                }
            } else if !matches!(decl.value.last(), Some(ComponentValue::SassNestingDeclaration(_)))
                || decl.name.is_custom_property()
            {
                // No `;` after a nested declaration block (`background: { ... }`),
                // except a custom-property rule block (`--p: { ... };`).
                // The `--*` exception is a known divergence (Prettier leaves the block `;`-less).
                write!(f, ";");
            }
        }
        Statement::AtRule(at_rule) => at_rule::write_at_rule(at_rule, f),
        // A css-in-js placeholder standing in for a whole statement (`${mixin}`).
        // The host replaces the marker with `${expr}`; no separator is added here
        // (the statement loop and the host's template own that).
        Statement::Placeholder(placeholder) => {
            super::write_placeholder(placeholder, f);
            // Preserve a trailing `;` from the source
            // (Prettier keeps `${foo};` as `${foo};` and `${foo}` as `${foo}`):
            // the `;` is consumed by the statement separator, so recover it from the source gap.
            let end = placeholder.span.end;
            if end_with_semicolon(end, f) > end {
                write!(f, ";");
            }
        }
        Statement::LessVariableDeclaration(decl) => {
            if less::write_less_variable_declaration(decl, f) {
                write!(f, ";");
            }
        }
        Statement::LessMixinDefinition(def) => less::write_less_mixin_definition(def, f),
        Statement::LessConditionalQualifiedRule(rule) => {
            less::write_less_conditional_qualified_rule(rule, f);
        }
        Statement::LessMixinCall(call) => {
            less::write_less_mixin_call_statement(call, f);
            write!(f, ";");
        }
        Statement::SassVariableDeclaration(decl) => {
            scss::write_sass_variable_declaration(decl, f);
            write!(f, ";");
        }
        Statement::PostcssSimpleVarDeclaration(decl) => {
            postcss_simple_vars::write_postcss_simple_var_declaration(decl, f);
            write!(f, ";");
        }
        Statement::SassIfAtRule(if_rule) => scss::write_sass_if_at_rule(if_rule, f),
        Statement::UnknownSassAtRule(unknown) => {
            // Same string-params contract as the Unknown prelude in `write_at_rule`:
            // Prettier prints unknown at-rule params verbatim.
            let name_span = to_span(unknown.name.span());
            at_rule::write_at_rule_name(name_span, f);
            let region_end = params_region_end(unknown.block.as_ref(), unknown.span.end, f);
            let prelude_start =
                unknown.prelude.as_ref().map_or(region_end, |prelude| prelude.span().start);
            at_rule::write_verbatim_at_rule_tail(
                name_span.end,
                prelude_start,
                unknown.block.as_ref(),
                region_end,
                f,
            );
        }
        Statement::KeyframeBlock(keyframe_block) => {
            // Comments follow the list-separator rule (pre-comma stays before the comma, post-comma leads the next selector).
            // Prettier instead keeps a COMMENTED selector list verbatim on one line.
            for (i, sel) in keyframe_block.selectors.iter().enumerate() {
                if i > 0 {
                    value::write_group_comma(
                        keyframe_block.comma_spans.get(i - 1).map(|sp| sp.start),
                        f,
                    );
                    write!(f, hard_line_break());
                }
                value::flush_value_comments(sel.span().start, f);
                selector::write_keyframe_selector(sel, f);
            }
            // Trailing comments before `{` stay on the selector line
            value::flush_trailing_value_comments(keyframe_block.block.span().start, f);
            write!(f, space());
            write_block(&keyframe_block.block, f);
        }
        Statement::LessExtendRule(rule) => {
            less::write_less_extend_rule(rule, f);
            write_terminator_tail_comments(rule.span.end, f);
            write!(f, ";");
        }
        // Not yet ported: emit the original source verbatim.
        // - LessFunctionCall
        // - LessVariableCall
        _ => {
            let span = to_span(stmt.span());
            let source = f.context().source_text();
            write!(f, text(source.text_for(&span)));
            f.context().comments().take_before(span.end);
            write_terminator_tail_comments(span.end, f);
            write!(f, ";");
        }
    }
}

/// Mirrors Prettier's `css-rule`.
fn write_qualified_rule<'a>(rule: &QualifiedRule<'a>, f: &mut CssFormatter<'_, 'a>) {
    let sel_start = rule.selector.span().start;
    let block_start = rule.block.span().start;
    // Comments inside the selector (both `//` and `/* */`) make Prettier print the raw selector verbatim (`selector-unknown`).
    // Reordering them would change which compound they annotate.
    // A trailing `//` comment pushes `{` to the next line.
    if has_comments_between(sel_start, block_start, f) {
        write_verbatim_prelude_rule(sel_start, &rule.block, false, f);
        return;
    }
    selector::write_selector_list(&rule.selector, selector::SelectorListStyle::Hard, f);
    let selector_end = to_span(rule.selector.span()).end;
    let selector_text = f.context().source_text().slice_range(sel_start, selector_end);
    if !selector::ends_with_escape_terminator(selector_text) {
        write!(f, space());
    }
    let is_icss = selector::is_icss_selector(&rule.selector);
    let was = f.context().in_icss_rule().replace(is_icss);
    write_block(&rule.block, f);
    f.context().in_icss_rule().set(was);
}

/// A declaration-shaped rule with a raw prelude
/// (`sans: "Sans" { ... }`; see `UnknownQualifiedRule` in `oxc-css-parser`).
/// Prettier prints the prelude verbatim, interior whitespace and newlines included,
/// unlike selector garbage mode's collapsing.
fn write_unknown_qualified_rule<'a>(rule: &UnknownQualifiedRule<'a>, f: &mut CssFormatter<'_, 'a>) {
    write_verbatim_prelude_rule(rule.span.start, &rule.block, false, f);
}

/// Prelude printed verbatim from `start` to the block,
/// then the block (Prettier's `selector-unknown` path).
/// Comments inside the prelude ride the verbatim slice;
/// a trailing `//` comment pushes `{` to the next line (`lastLineHasInlineComment`).
/// `adjust` = Less preludes run number/string adjustment;
/// CSS raw preludes and commented selectors stay byte-verbatim.
pub(super) fn write_verbatim_prelude_rule<'a>(
    start: u32,
    block: &SimpleBlock<'a>,
    adjust: bool,
    f: &mut CssFormatter<'_, 'a>,
) {
    let source = f.context().source_text();
    let block_start = block.span.start;
    let raw = source.slice_range(start, block_start).trim_end();
    let _ = f.context().comments().take_before(block_start);
    if adjust {
        value::write_adjusted_verbatim(raw, f);
    } else {
        write!(f, text(raw));
    }
    if last_line_has_inline_comment(raw) {
        write!(f, hard_line_break());
    } else {
        write!(f, space());
    }
    write_block(block, f);
}

/// Mirrors Prettier's `css-decl`.
/// Writes no `;`: the caller does.
pub(super) fn write_declaration<'a>(decl: &Declaration<'a>, f: &mut CssFormatter<'_, 'a>) {
    write_declaration_until(decl, None, f);
}

/// [`write_declaration`] whose trailing comments wrap up to `tail_end` instead of its `;`
/// (a `@supports` declaration's `)`).
pub(super) fn write_declaration_until<'a>(
    decl: &Declaration<'a>,
    tail_end: Option<u32>,
    f: &mut CssFormatter<'_, 'a>,
) {
    let source = f.context().source_text();
    let name_span = to_span(decl.name.span());
    let prop = source.text_for(&name_span);
    let is_custom_property = decl.name.is_custom_property();
    // postcss keeps the IE `*color` prefix as part of the prop, so Prettier preserves it
    if decl.name_prefix {
        write!(f, text("*"));
    }
    if decl.name.has_placeholder() {
        // A css-in-js placeholder property name (`${foo}: ...`, `${a}-${b}: ...`) holds typed markers
        // the host replaces with `${expr}`; never lowercase it like a real property.
        selector::write_interpolable_ident(&decl.name, f);
    } else if is_custom_property
        || f.context().in_less_detached().get()
        || f.context().in_icss_rule().get()
    {
        // Custom property names are case-sensitive: decided on the decoded name,
        // so an escaped `\-\-Foo` keeps its source spelling too (`write_maybe_lowercase` only sees the literal `--`).
        // Less detached rulesets (`parentNode.variable`) and ICSS rules (`insideIcssRuleNode`) keep property-name casing as well.
        write!(f, text(prop));
    } else {
        write_maybe_lowercase(prop, f);
    }
    // Tailwind's `--color-*`, the counterpart of `name_prefix`
    if decl.name_suffix {
        write!(f, "*");
    }
    let name_end = name_span.end + u32::from(decl.name_suffix);
    // An interpolated name (`#{/* c */ $p}`) prints its comments as written
    value::claim_comments_in(name_span, f);
    // Prettier prints the WHOLE `raws.between`
    // (prop → value, `:` and any comments included) trimmed but otherwise verbatim,
    // with a space before a leading `//` comment and a space before the value.
    let colon_end = decl.colon_span.end;
    let between_upper = if decl.value.is_empty() { colon_end } else { decl.value[0].span().start };
    let between = source.slice_range(name_end, between_upper);
    let trimmed_between = between.trim_ascii();
    // `lastLineHasInlineComment`: the value drops to the next line,
    // one indent under the prop (`indent([hardline, dedent(value)])`).
    // Printed as written, as Prettier does, with a `//`, a Less merge marker or a line break inside it
    // (a comment starting a line after the `:` or alone on its line keeps it, and so does a second pass);
    // otherwise its block comments are spaced (DIVERGENCES.md#declaration-colon-comments)
    let verbatim_between = trimmed_between != ":"
        && (decl.less_property_merge.is_some()
            || trimmed_between.contains('\n')
            || f.context()
                .comments()
                .iter_before(between_upper)
                .any(|c| c.inline && c.span.start >= name_end));
    // The value starts the next line after a `//`, and after a block comment ending its source line
    // (`BlockCommentAfter::Space`)
    let between_breaks = trimmed_between != ":"
        && (trimmed_between.rsplit(['\n', '\r']).next().unwrap_or(trimmed_between).contains("//")
            || f.context()
                .comments()
                .iter_before(between_upper)
                .last()
                .is_some_and(|&c| c.span.start >= decl.colon_span.end && breaks_after(c, source)));
    // A Less merge marker (`prop+: val` / `prop+_: val`)
    // glues to the property name and its spaces drop, leaving only `:`
    // (as Prettier since #19517; the SPACED `+_` is ours alone, postcss-less cannot parse it).
    // Comments around the marker keep the verbatim path.
    let merge_marker =
        decl.less_property_merge.as_ref().map(|merge| to_span(merge.span)).filter(|span| {
            source.slice_range(name_end, span.start).trim_ascii().is_empty()
                && source.slice_range(span.end, between_upper).trim_ascii() == ":"
        });
    if let Some(span) = merge_marker {
        write!(f, text(source.text_for(&span)));
        write!(f, ":");
    } else if trimmed_between == ":" {
        write!(f, ":");
    } else if !verbatim_between {
        // Block comments around the `:` are spaced as in a media feature (`prop /* c */: /* d */ value`).
        value::write_colon(decl.colon_span.start, f);
        value::flush_trailing_value_comments(between_upper, f);
    } else {
        let _ = f.context().comments().take_before(between_upper);
        if trimmed_between.starts_with("//") {
            write!(f, space());
        }
        // Runs of spaces before a same-line `//` comment collapse to one
        // (postcss-less keeps inline comments out of `raws.between`).
        if trimmed_between.contains("  //") {
            let mut out = String::with_capacity(trimmed_between.len());
            for (i, line) in trimmed_between.split('\n').enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                if let Some(pos) = line.find("//") {
                    let (head, tail) = line.split_at(pos);
                    let trimmed_head = head.trim_end();
                    if head.len() > trimmed_head.len() + 1 && !trimmed_head.is_empty() {
                        out.push_str(trimmed_head);
                        out.push(' ');
                        out.push_str(tail);
                        continue;
                    }
                }
                out.push_str(line);
            }
            write!(f, text(f.allocator().alloc_str(&out)));
        } else {
            write!(f, text(trimmed_between));
        }
    }
    // A custom property's whitespace-only value is printed as written, `!important` glued to it
    let mut verbatim_empty_value = false;
    if decl.value.is_empty() {
        // An empty value prints as `prop:;`, except a custom property's whitespace-only value,
        // which is its value: `--x: ;` substitutes a space where `--x:;` substitutes nothing, so it is kept verbatim.
        // Scan up to the `;` (or the `!important`) in the source.
        if is_custom_property {
            let colon_end = decl.colon_span.end;
            let bytes = source.as_bytes();
            let mut i = colon_end as usize;
            while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
                i += 1;
            }
            verbatim_empty_value = match &decl.important {
                Some(important) => i == important.span.start as usize,
                None => i < bytes.len() && bytes[i] == b';',
            };
            if verbatim_empty_value && i > colon_end as usize {
                write!(f, text(source.slice_range(colon_end, u32::try_from(i).unwrap())));
            }
        }
    } else {
        write!(f, space());

        // `filter: progid:...` values are printed verbatim
        // (the parser accepts the prefix case-insensitively; postcss rejects an uppercase one).
        let value_start = decl.value[0].span().start;
        let value_end = decl.value[decl.value.len() - 1].span().end;
        let value_text = source.slice_range(value_start, value_end);
        if value_text
            .as_bytes()
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"progid:"))
        {
            value::write_verbatim_value(Span::new(value_start, value_end), f);
        } else if (value_text.contains("\\(") || value_text.contains("\\)"))
            && value_text.contains('\n')
        {
            // Escaped parens break postcss's value parser:
            // the whole value is a `value-unknown`, printed verbatim.
            value::write_verbatim_value(Span::new(value_start, value_end), f);
        } else if (value_text.starts_with('"') || value_text.starts_with('\''))
            && value_text.ends_with(value_text.as_bytes()[0] as char)
            && value_text[1..value_text.len() - 1].contains("#{")
            && decl.value.len() > 1
            // Only when oxc-css-parser split ONE string apart (no gaps between parts).
            && decl.value.windows(2).all(|w| {
                is_glued(w[0].span(), w[1].span())
            })
        {
            // A string containing SCSS interpolation that `oxc-css-parser` tokenized apart (`"#{".5"}"`):
            // print the pieces glued.
            // Numbers get normalized, strings keep their quotes.
            // Interpolation among the pieces → `value-unknown`: verbatim,
            // except bare quoted numbers, which postcss saw unquoted.
            value::write_requoted_verbatim(Span::new(value_start, value_end), f);
        } else if is_custom_property
            && value_text.starts_with('{')
            // A Scss nesting block is typed: the value writer prints its statements.
            && !matches!(decl.value, [ComponentValue::SassNestingDeclaration(..)])
        {
            if let Some(tokens) = custom_property_block(&decl.value) {
                value::flush_value_comments(value_start, f);
                write_custom_property_block(&tokens, f);
            } else {
                // Unparsable rule-ish value (e.g. missing `;` swallowed the following declarations):
                // keep the source verbatim.
                write!(f, text(value_text));
            }
            // The raw text includes any comments; drop them from the cursor.
            let _ = f.context().comments().take_before(value_end);
        } else if decl.value_is_raw && is_custom_property {
            // Text the typed grammar could not read (`--z: */;`, `--x: 1px !foo;`, // Scss `--x: // (\n);`):
            // verbatim in every variant (DIVERGENCES.md#custom-property-raw-verbatim).
            value::write_verbatim_value(Span::new(value_start, value_end), f);
        } else {
            // Typed values, plus a normal property's raw `<any-value>` fallback:
            // the spec says that value is component values,
            // so raw there is only a hole in our grammar and the value writer lays it out like typed tokens.
            let values = decl.value;
            // The decoded name: an escaped `\66ont` is still `font` to the value rules
            let prop_lower = match &decl.name {
                InterpolableIdent::Literal(ident) => ident.name,
                _ => prop,
            }
            .cow_to_ascii_lowercase();
            let prop_lower: &'a str = arena_cow_str(&prop_lower, f);

            let ctx = ValueContext {
                decl_prop: Some(prop_lower),
                // Prettier applies `removeLines` to `composes` values.
                no_break: prop_lower == "composes",
                // Prettier's printer counts a multi-line between's FULL width,
                // so the first trailing comment always wraps.
                // (only where it is printed as written)
                tail_break: verbatim_between && trimmed_between.contains('\n'),
                ..ValueContext::default()
            };

            // The `;` position bounds wrapped trailing comments.
            // Only when such comments exist (keeps simple declarations on the single-component fast path).
            let decl_end_pre = decl.span().end;
            let bound = tail_end.unwrap_or_else(|| {
                let semi = end_with_semicolon(decl_end_pre, f);
                if semi > decl_end_pre { semi - 1 } else { decl_end_pre }
            });
            // A single interpolated component is exempt,
            // its fill-chunk fit ignores the line tail (see `is_single_sass_interpolation`).
            let has_tail = decl.important.is_none()
                && !value::is_single_sass_interpolation(values)
                && f.context().comments().iter_before(bound).any(|c| c.span.start >= value_end);
            let ctx = ValueContext { tail_bound: has_tail.then_some(bound), ..ctx };
            // `prop: <values> { decls }`:
            // A trailing nested block hugs the declaration; leading values are space-joined flat.
            if let Some(ComponentValue::SassNestingDeclaration(nesting)) = values.last() {
                for v in &values[..values.len() - 1] {
                    value::write_component_value(v, ctx, f);
                    write!(f, space());
                }
                write_block(&nesting.block, f);
                return;
            }
            if between_breaks {
                // `indent([hardline, dedent(value)])`,
                // the value's own indent is cancelled so it sits exactly one level under the prop.
                let body = format_with(move |f: &mut CssFormatter<'_, 'a>| {
                    write!(f, hard_line_break());
                    let inner = format_with(move |f: &mut CssFormatter<'_, 'a>| {
                        value::write_declaration_value(values, ctx, f);
                    });
                    write!(f, dedent(&inner));
                });
                write!(f, indent(&body));
            } else {
                value::write_declaration_value(values, ctx, f);
            }
        }
    }
    if let Some(important) = &decl.important {
        if verbatim_empty_value {
            value::write_important_annotation(important, f);
        } else {
            value::write_trailing_important(important, f);
        }
    }
    write_terminator_tail_comments(decl.span().end, f);
}

/// Comments between a declaration's content and its `;` (`value /* c */;`), kept in place.
/// The `;` position bounds the flush, so a comment after `;` stays for the trailing-comment pass;
/// the trivia up to the `;` is the formatter's, so a source gap before it (`/* c */ ;`) is not kept.
pub(super) fn write_terminator_tail_comments(content_end: u32, f: &mut CssFormatter<'_, '_>) {
    let end = end_with_semicolon(content_end, f);
    let bound = if end > content_end { end - 1 } else { content_end };
    value::flush_trailing_value_comments(bound, f);
}

/// The tokens of a `--prop: { a: b; c: d }` rule-block value:
/// one brace block (postcss re-parses it as a rule) and nothing after it.
fn custom_property_block<'v>(values: &'v [ComponentValue<'_>]) -> Option<Vec<&'v Lexed>> {
    let tokens = values
        .iter()
        .map(|value| match value {
            ComponentValue::TokenWithSpan(token) => Some(token),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let (first, last) = (tokens.first()?, tokens.last()?);
    let braces =
        tokens.iter().filter(|t| matches!(t.token, Token::LBrace(..) | Token::HashLBrace(..)));
    (matches!(first.token, Token::LBrace(..))
        && matches!(last.token, Token::RBrace(..))
        && tokens.len() > 1
        && braces.count() == 1)
        .then_some(tokens)
}

/// A declaration of a [`custom_property_block`]: its tokens, the comments on their own lines
/// before it, and a comment after its `;` on the same line.
struct BlockDeclaration<'s, 't> {
    leading: Vec<&'s str>,
    tokens: &'t [&'t Lexed],
    /// Where its text ends: at its `;`, or after its last token.
    end: u32,
    trailing: Option<&'s str>,
}

/// Prints a [`custom_property_block`] by its tokens, so a `;` in a string, a comment, an escape
/// or a nested bracket stays inside its declaration:
/// one declaration per line, normalized `prop: value;` spacing.
fn write_custom_property_block<'a>(tokens: &[&Lexed], f: &mut CssFormatter<'_, 'a>) {
    let source = f.context().source_text();
    let span = |token: &Lexed| to_span(token.span);
    let inner = &tokens[1..tokens.len() - 1];
    let mut declarations: Vec<BlockDeclaration<'a, '_>> = vec![];
    let mut cursor = span(tokens[0]).end;
    let mut depth = 0_usize;
    let mut segment_start = 0;
    for (i, token) in inner.iter().enumerate() {
        match token.token {
            Token::LParen(..) | Token::LBracket(..) | Token::LBrace(..) | Token::HashLBrace(..) => {
                depth += 1;
            }
            Token::RParen(..) | Token::RBracket(..) | Token::RBrace(..) => {
                depth = depth.saturating_sub(1);
            }
            Token::Semicolon(..) if depth == 0 => {
                let segment = &inner[segment_start..i];
                if let Some(first) = segment.first() {
                    let leading = take_gap(source, &mut declarations, cursor, span(first).start);
                    declarations.push(BlockDeclaration {
                        leading,
                        tokens: segment,
                        end: span(token).start,
                        trailing: None,
                    });
                }
                cursor = span(token).end;
                segment_start = i + 1;
            }
            _ => {}
        }
    }
    let rest = &inner[segment_start..];
    if let Some(first) = rest.first() {
        let leading = take_gap(source, &mut declarations, cursor, span(first).start);
        let end = span(rest[rest.len() - 1]).end;
        declarations.push(BlockDeclaration { leading, tokens: rest, end, trailing: None });
        cursor = end;
    }
    let closing = take_gap(source, &mut declarations, cursor, span(tokens[tokens.len() - 1]).start);
    if declarations.is_empty() && closing.is_empty() {
        write!(f, ["{", hard_line_break(), "}"]);
        return;
    }
    let body = format_with(move |f: &mut CssFormatter<'_, 'a>| {
        for declaration in &declarations {
            for comment in &declaration.leading {
                write!(f, hard_line_break());
                write_block_comment(comment, f);
            }
            write!(f, hard_line_break());
            let colon = declaration.tokens.iter().position(|t| matches!(t.token, Token::Colon(..)));
            match colon {
                Some(colon) => {
                    let (name, value) = declaration.tokens.split_at(colon);
                    let colon_span = span(value[0]);
                    // The name as written, with its comments: `color/* c */`.
                    if let Some(first) = name.first() {
                        let name = source.slice_range(span(first).start, colon_span.start);
                        write!(f, text(name.trim_end()));
                    }
                    write!(f, ":");
                    let value = &value[1..];
                    let value_start = value.first().map_or(declaration.end, |t| span(t).start);
                    for (_, comment) in
                        gap_comments(source.slice_range(colon_span.end, value_start))
                    {
                        write!(f, space());
                        write_block_comment(comment, f);
                    }
                    if !value.is_empty() {
                        write!(f, space());
                        write_block_tokens(value, f);
                    }
                }
                None => write_block_tokens(declaration.tokens, f),
            }
            let last_end = span(declaration.tokens[declaration.tokens.len() - 1]).end;
            if last_end < declaration.end {
                for (_, comment) in gap_comments(source.slice_range(last_end, declaration.end)) {
                    write!(f, space());
                    write_block_comment(comment, f);
                }
            }
            write!(f, ";");
            if let Some(comment) = declaration.trailing {
                write!(f, space());
                write_block_comment(comment, f);
            }
        }
        for comment in &closing {
            write!(f, hard_line_break());
            write_block_comment(comment, f);
        }
    });
    write!(f, ["{", indent(&body), hard_line_break(), "}"]);
}

/// The comments between `from` and `until`, before the next declaration of a
/// [`custom_property_block`]: the first one goes to the previous declaration when it is on that
/// declaration's line.
fn take_gap<'v>(
    source: SourceText<'v>,
    declarations: &mut [BlockDeclaration<'v, '_>],
    from: u32,
    until: u32,
) -> Vec<&'v str> {
    let gap: &'v str = source.slice_range(from, until);
    let mut leading = vec![];
    for (at, comment) in gap_comments(gap) {
        let same_line = !gap[..at].contains('\n');
        match declarations.last_mut() {
            Some(last) if same_line && last.trailing.is_none() && leading.is_empty() => {
                last.trailing = Some(comment);
            }
            _ => leading.push(comment),
        }
    }
    leading
}

/// Each `/* */` comment in `gap`, the text between two tokens, with its offset there.
fn gap_comments(gap: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut from = 0;
    std::iter::from_fn(move || {
        let at = from + gap[from..].find("/*")?;
        let end = gap[at + 2..].find("*/").map_or(gap.len(), |close| at + 2 + close + 2);
        from = end;
        Some((at, &gap[at..end]))
    })
}

/// A comment of a [`custom_property_block`], each of its lines trimmed.
fn write_block_comment<'a>(comment: &'a str, f: &mut CssFormatter<'_, 'a>) {
    for (i, line) in comment.lines().map(str::trim).enumerate() {
        if i > 0 {
            write!(f, hard_line_break());
        }
        write!(f, text(line));
    }
}

/// `tokens` as written, with a line break where the source breaks between two of them,
/// a single space where it has other whitespace, and each comment between them kept.
fn write_block_tokens<'a>(tokens: &[&Lexed], f: &mut CssFormatter<'_, 'a>) {
    let source = f.context().source_text();
    let mut previous: Option<u32> = None;
    for token in tokens {
        let token_span = to_span(token.span);
        if let Some(end) = previous {
            let gap: &'a str = source.slice_range(end, token_span.start);
            if !gap.is_empty() {
                let separate = |f: &mut CssFormatter<'_, 'a>, gap: &str| {
                    if gap.contains('\n') {
                        write!(f, hard_line_break());
                    } else if !gap.is_empty() {
                        write!(f, space());
                    }
                };
                let mut from = 0;
                for (at, comment) in gap_comments(gap) {
                    separate(f, &gap[from..at]);
                    write_block_comment(comment, f);
                    from = at + comment.len();
                }
                separate(f, &gap[from..]);
            }
        }
        write!(f, text(source.text_for(&token_span)));
        previous = Some(token_span.end);
    }
}

/// Mirrors Prettier's block printing: `{` + indented statements + `}`.
/// An empty block prints as `{\n}`.
pub(super) fn write_block<'a>(block: &SimpleBlock<'a>, f: &mut CssFormatter<'_, 'a>) {
    let block_span = block.span;
    let r_curly = block_span.end.saturating_sub(1);

    write!(f, "{");

    if block.statements.is_empty() {
        // Dangling comments inside an otherwise empty block
        let comments = f.context().comments().take_before(r_curly);
        if comments.is_empty() {
            write!(f, hard_line_break());
        } else {
            let body = format_with(|f: &mut CssFormatter<'_, 'a>| {
                write_comments(comments, false, f);
            });
            write!(f, block_indent(&body));
        }
    } else {
        let body = format_with(|f: &mut CssFormatter<'_, 'a>| {
            write_statement_sequence_bounded(block.statements, r_curly, false, f);
            let last_end = block.statements.last().map_or(block_span.start, |s| stmt_end(s, f));
            flush_trailing_inside_comments(last_end, r_curly, f);
        });
        write!(f, block_indent(&body));
    }

    write!(f, "}");
}
