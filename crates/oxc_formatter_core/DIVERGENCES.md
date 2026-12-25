# Known divergences

Admission reasons and rules: see `FORMATTER_POLICY.md` "Known divergences".

## fill-separator-measure

- Why: uniform-rule (a printed space counts toward the print width wherever it sits)
- Pin: `src/printer/mod.rs` (its test fill_wraps_the_word_after_a_separator_that_would_pass_the_width)

```text
/* input (print width 10) */
["xxxxxxx", fill([line, "aa", line, "bb", line, "cc"])]

/* ours */
xxxxxxx aa
bb cc

/* prettier */
xxxxxxx aa bb
cc
```

A fill measures the space of the line before its next item, and wraps that item when the space and the item pass the print width.
Prettier's `fits` charges a line's space only when a string follows it in the measured doc,
so in a fill whose words sit in the separator slots (prettier-plugin-svelte's text) it lets the word after the line run past the width.

## flat-adjacent-spaces-merge

- Why: cost (the printer holds one pending space, not a count)
- Pin: `src/printer/mod.rs` (its test two_flat_spaces_in_a_row_print_one)

```text
/* input */
group(["a", soft_line_or_space, soft_line_or_space, "b"])

/* ours */
a b

/* prettier */
a  b
```

A line printed flat as a space sets one pending space, and the next visible content prints it, so two such lines in a row print one space.
Prettier prints a space for each line, so prettier-plugin-svelte's `{#if a}  {/if}` keeps both spaces.
This is observed printer behavior, not a recorded design decision; the difference is layout-only and needs adjacent flat lines with nothing between them.
Matching it would count the pending spaces, in the printer and in the measure of a group printed flat.

## line-start-line-collapse

- Why: uniform-rule (a blank line comes only from `empty_line` and `exact_line_breaks`)
- Pin: `src/printer/mod.rs` (its test a_soft_line_at_the_start_of_a_line_prints_nothing)

```text
/* input */
group(["a", hardline, softline, "b"])

/* ours */
a
b

/* prettier */
a

b
```

A line printed broken starts a new line only when the current line has content, so a line right after a line break prints nothing.
Prettier prints every broken line, so a soft line after a hard line leaves a blank line.

## multiline-text-measure

- Why: uniform-rule (a line break ends the measured line wherever it sits)
- Pin: `src/printer/mod.rs` (its test a_line_break_inside_text_ends_the_measured_line)

```text
/* input (print width 10) */
[group(["a", softline, "b"]), "\ncccccccccccc"]   (the text does not expand its parent)

/* ours */
ab
cccccccccccc

/* prettier */
a
b
cccccccccccc
```

`fits` measures a text up to its first line break, and the line break ends the measured line.
Prettier's `fits` adds a string's whole width, so the text after a line break inside a string
(a multi-line comment that prettier-plugin-svelte prints as one string) counts toward the line before it.
