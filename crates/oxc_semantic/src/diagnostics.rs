use std::borrow::Cow;

use oxc_diagnostics::OxcDiagnostic;
use oxc_span::Span;

#[cold]
fn ts_error<M: Into<Cow<'static, str>>>(code: &'static str, message: M) -> OxcDiagnostic {
    OxcDiagnostic::error(message).with_error_code("TS", code)
}

/// TS(2300): Duplicate identifier 'x'.
#[cold]
pub fn redeclaration(x0: &str, span1: Span, span2: Span) -> OxcDiagnostic {
    ts_error("2300", format!("Identifier `{x0}` has already been declared")).with_labels([
        span1.label(format!("`{x0}` has already been declared here")),
        span2.label("It can not be redeclared here"),
    ])
}

/// TS(2804): Duplicate identifier '#x'. Static and instance elements cannot share the same private name.
#[cold]
pub fn static_and_instance_private_identifier(
    x0: impl std::fmt::Display,
    span1: Span,
    span2: Span,
) -> OxcDiagnostic {
    ts_error(
        "2804",
        format!("Duplicate identifier `#{x0}`. Static and instance elements cannot share the same private name."),
    )
    .with_labels([span1.label(format!("`#{x0}` has already been declared here")), span2.label("It can not be redeclared here")])
}

/// TS(1117): An object literal cannot have multiple properties with the same name.
#[cold]
pub fn duplicate_proto(span1: Span, span2: Span) -> OxcDiagnostic {
    ts_error("1117", "Redefinition of `__proto__` property").with_labels([
        span1.label("`__proto__` has already been defined here"),
        span2.label("It can not be redefined here"),
    ])
}

/// TS(2304): Cannot find name 'x'.
#[cold]
pub fn undefined_export(x0: &str, suggestion: Option<&str>, span1: Span) -> OxcDiagnostic {
    let mut diagnostic =
        ts_error("2304", format!("Export '{x0}' is not defined")).with_label(span1);
    if let Some(suggestion) = suggestion {
        diagnostic = diagnostic.with_help(format!("Did you mean '{suggestion}'?"));
    }
    diagnostic
}

/// TS(18037): 'await' expression cannot be used inside a class static block.
#[cold]
pub fn class_static_block_await(span: Span) -> OxcDiagnostic {
    ts_error("18037", "Cannot use await in class static initialization block").with_label(span)
}

/// TS(18038): 'for await' loops cannot be used inside a class static block.
#[cold]
pub fn class_static_block_for_await(span: Span) -> OxcDiagnostic {
    ts_error("18038", "Cannot use 'for await' in class static initialization block")
        .with_label(span)
}

/// TS(18054): 'await using' statements cannot be used inside a class static block.
#[cold]
pub fn class_static_block_await_using(span: Span) -> OxcDiagnostic {
    ts_error("18054", "Cannot use 'await using' in class static initialization block")
        .with_label(span)
}

#[cold]
pub fn reserved_keyword(x0: &str, span1: Span, context: ReservedKeywordContext) -> OxcDiagnostic {
    let diagnostic = ts_error("1212", format!("The keyword '{x0}' is reserved")).with_label(span1);
    match context {
        ReservedKeywordContext::StrictMode => {
            diagnostic.with_note("This identifier is reserved in strict mode code")
        }
        ReservedKeywordContext::Class => {
            diagnostic.with_note("Classes are always strict mode code")
        }
        ReservedKeywordContext::Module => {
            diagnostic.with_note("Modules are always strict mode code")
        }
        ReservedKeywordContext::ModuleAwait => {
            diagnostic.with_note("The identifier `await` is reserved in module code")
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ReservedKeywordContext {
    StrictMode,
    Class,
    Module,
    ModuleAwait,
}

#[cold]
pub fn unexpected_identifier_assign(
    x0: &str,
    span1: Span,
    context: UnexpectedIdentifierAssignContext,
) -> OxcDiagnostic {
    let diagnostic =
        ts_error("1100", format!("Cannot assign to '{x0}' in strict mode")).with_label(span1);
    match context {
        UnexpectedIdentifierAssignContext::StrictMode => {
            diagnostic.with_note("This is strict mode code")
        }
        UnexpectedIdentifierAssignContext::Class => {
            diagnostic.with_note("Classes are always strict mode code")
        }
        UnexpectedIdentifierAssignContext::Module => {
            diagnostic.with_note("Modules are always strict mode code")
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum UnexpectedIdentifierAssignContext {
    StrictMode,
    Class,
    Module,
}

#[cold]
pub fn invalid_let_declaration(x0: &str, span1: Span) -> OxcDiagnostic {
    OxcDiagnostic::error(format!(
        "`let` cannot be declared as a variable name inside of a `{x0}` declaration"
    ))
    .with_label(span1)
}

#[cold]
pub fn unexpected_arguments(x0: &str, span1: Span) -> OxcDiagnostic {
    OxcDiagnostic::error(format!("'arguments' is not allowed in {x0}"))
        .with_label(span1)
        .with_help("Assign the 'arguments' variable to a temporary variable outside")
}

/// TS(18016): Private identifiers are not allowed outside class bodies.
#[cold]
pub fn private_not_in_class(x0: &str, span1: Span) -> OxcDiagnostic {
    ts_error("18016", format!("Private identifier '#{x0}' is not allowed outside class bodies"))
        .with_label(span1)
}

/// TS(1111): Private field '#x' must be declared in an enclosing class.
#[cold]
pub fn private_field_undeclared(x0: &str, suggestion: Option<&str>, span1: Span) -> OxcDiagnostic {
    let mut diagnostic =
        ts_error("1111", format!("Private field '#{x0}' must be declared in an enclosing class"))
            .with_label(span1);
    if let Some(suggestion) = suggestion {
        diagnostic = diagnostic.with_help(format!("Did you mean '#{suggestion}'?"));
    }
    diagnostic
}

/// TS(1121): Octal literals are not allowed.
#[cold]
pub fn octal_literal(span: Span, is_ts: bool) -> OxcDiagnostic {
    if is_ts {
        return ts_error("1121", "Octal literals are not allowed")
            .with_help("Use the '0o' prefix instead")
            .with_label(span);
    }
    ts_error("1121", "'0'-prefixed octal literals and octal escape sequences are deprecated")
        .with_help("for octal literals use the '0o' prefix instead")
        .with_label(span)
}

/// TS(1487): Octal escape sequences are not allowed.
#[cold]
pub fn octal_escape(span: Span, is_ts: bool) -> OxcDiagnostic {
    if is_ts {
        return ts_error("1487", "Octal escape sequences are not allowed")
            .with_help("Use a hexadecimal escape instead")
            .with_label(span);
    }
    ts_error("1487", "'0'-prefixed octal literals and octal escape sequences are deprecated")
        .with_help("for octal escapes use the '\\x' or '\\u' escape instead")
        .with_label(span)
}

/// TS(1489): Decimals with leading zeros are not allowed.
#[cold]
pub fn leading_zero_decimal(span: Span, is_ts: bool) -> OxcDiagnostic {
    if is_ts {
        return ts_error("1489", "Decimals with leading zeros are not allowed")
            .with_help("Remove the leading zero")
            .with_label(span);
    }
    ts_error("1489", "Decimals with leading zeros are not allowed in strict mode")
        .with_help("remove the leading zero")
        .with_label(span)
}

/// TS(1488): Escape sequence '\8' is not allowed.
#[cold]
pub fn non_octal_decimal_escape_sequence(span: Span, is_ts: bool) -> OxcDiagnostic {
    if is_ts {
        return ts_error("1488", r"Escape sequences '\8' and '\9' are not allowed")
            .with_label(span);
    }
    ts_error("1488", "Invalid escape sequence")
        .with_help("\\8 and \\9 are not allowed in strict mode")
        .with_label(span)
}

/// TS(1347): 'use strict' directive cannot be used with non-simple parameter list.
#[cold]
pub fn illegal_use_strict(span: Span) -> OxcDiagnostic {
    ts_error(
        "1347",
        "Illegal 'use strict' directive in function with non-simple parameter list",
    )
    .with_label(span)
    .with_help(
        "Wrap this function with an IIFE with a 'use strict' directive that returns this function",
    )
}

#[cold]
pub fn using_declaration_not_allowed_in_script(span: Span) -> OxcDiagnostic {
    OxcDiagnostic::error("'using' declarations are not allowed at the top level of a script")
        .with_help("Wrap this code in a block or use a module")
        .with_label(span)
}

#[cold]
pub fn function_declaration_strict(span: Span) -> OxcDiagnostic {
    OxcDiagnostic::error("Invalid function declaration")
        .with_help(
            "In strict mode code, functions can only be declared at top level or inside a block",
        )
        .with_label(span)
}

#[cold]
pub fn function_declaration_non_strict(span: Span) -> OxcDiagnostic {
    OxcDiagnostic::error("Invalid function declaration")
        .with_help("In non-strict mode code, functions can only be declared at top level, inside a block, or as the body of an if statement")
        .with_label(span)
}

#[cold]
pub fn with_statement(span: Span) -> OxcDiagnostic {
    ts_error("1101", "'with' statements are not allowed").with_label(span)
}

/// TS(1107): Jump target cannot cross function boundary.
#[cold]
pub fn invalid_label_jump_target(span: Span) -> OxcDiagnostic {
    ts_error("1107", "Jump target cannot cross function boundary.").with_label(span)
}

#[cold]
pub fn invalid_label_target(suggestion: Option<&str>, span: Span) -> OxcDiagnostic {
    let mut diagnostic = OxcDiagnostic::error("Use of undefined label").with_label(span);
    if let Some(suggestion) = suggestion {
        diagnostic = diagnostic.with_help(format!("Did you mean '{suggestion}'?"));
    }
    diagnostic
}

/// TS(1115): A 'continue' statement can only jump to a label of an enclosing iteration statement.
#[cold]
pub fn invalid_label_non_iteration(x0: &str, span1: Span, span2: Span) -> OxcDiagnostic {
    ts_error("1115", format!("A `{x0}` statement can only jump to a label of an enclosing `for`, `while` or `do while` statement."))
        .with_labels([
            span1.label("This is an non-iteration statement"),
            span2.label("for this label")
        ])
}

/// TS(1105): A 'break' statement can only be used within an enclosing iteration or switch statement.
#[cold]
pub fn invalid_break(span: Span) -> OxcDiagnostic {
    ts_error("1105", "Illegal break statement")
        .with_help("A `break` statement can only be used within an enclosing iteration or switch statement.")
        .with_label(span)
}

/// TS(1104): A 'continue' statement can only be used within an enclosing iteration statement.
#[cold]
pub fn invalid_continue(span: Span) -> OxcDiagnostic {
    ts_error("1104", "Illegal continue statement: no surrounding iteration statement")
        .with_help("A `continue` statement can only be used within an enclosing `for`, `while` or `do while` ")
        .with_label(span)
}

/// TS(1114): Duplicate label 'a'.
#[cold]
pub fn label_redeclaration(x0: &str, span1: Span, span2: Span) -> OxcDiagnostic {
    ts_error("1114", format!("Label `{x0}` has already been declared")).with_labels([
        span1.label(format!("`{x0}` has already been declared here")),
        span2.label("It can not be redeclared here"),
    ])
}

#[cold]
pub fn unexpected_initializer_in_for_loop_head(x0: &str, span1: Span) -> OxcDiagnostic {
    OxcDiagnostic::error(format!("{x0} loop variable declaration may not have an initializer"))
        .with_label(span1)
}

/// TS(2392): Multiple constructor implementations are not allowed.
#[cold]
pub fn duplicate_constructor(span: Span, span1: Span) -> OxcDiagnostic {
    ts_error("2392", "Multiple constructor implementations are not allowed.").with_labels([
        span.label("constructor has already been declared here"),
        span1.label("it cannot be redeclared here"),
    ])
}

#[cold]
pub fn require_class_name(span: Span) -> OxcDiagnostic {
    OxcDiagnostic::error("A class name is required.").with_label(span)
}

#[cold]
pub fn type_predicate_only_in_return_type(span: Span) -> OxcDiagnostic {
    ts_error(
        "1228",
        "A type predicate is only allowed in return type position for functions and methods.",
    )
    .with_label(span)
}

/// TS(2335): 'super' can only be referenced in a derived class.
#[cold]
pub fn super_without_derived_class(span: Span, span1: Span) -> OxcDiagnostic {
    ts_error("2335", "'super' can only be referenced in a derived class.")
        .with_help("either remove this super, or extend the class")
        .with_labels([span.into(), span1.label("class does not have `extends`")])
}

#[cold]
pub fn unexpected_super_call(span: Span) -> OxcDiagnostic {
    ts_error("2337", "Super calls are not permitted outside constructors or in nested functions inside constructors.")
        .with_label(span)
}

#[cold]
pub fn unexpected_super_reference(span: Span) -> OxcDiagnostic {
    ts_error("2660", "'super' can only be referenced in members of derived classes or object literal expressions.")
        .with_label(span)
}

/// TS(1102): 'delete' cannot be called on an identifier in strict mode.
#[cold]
pub fn delete_of_unqualified(span: Span) -> OxcDiagnostic {
    ts_error("1102", "Delete of an unqualified identifier in strict mode.").with_label(span)
}

/// TS(18011): The operand of a 'delete' operator cannot be a private identifier.
#[cold]
pub fn delete_private_field(span: Span) -> OxcDiagnostic {
    ts_error("18011", "The operand of a 'delete' operator cannot be a private identifier.")
        .with_label(span)
}

#[cold]
pub fn await_or_yield_in_parameter(x0: &str, span1: Span) -> OxcDiagnostic {
    let code = if x0 == "await" { "2524" } else { "2523" };
    ts_error(code, format!("{x0} expression not allowed in formal parameter"))
        .with_label(span1.label(format!("{x0} expression not allowed in formal parameter")))
}

// TypeScript diagnostics

/// '?' at the end of a type is not valid TypeScript syntax. Did you mean to write 'number | undefined'?(17019)
#[cold]
pub fn jsdoc_type_modifier(
    modifier: char,
    is_start: bool,
    span: Span,
    suggested_type: &str,
) -> OxcDiagnostic {
    let (code, start_or_end) = if is_start { ("17020", "start") } else { ("17019", "end") };

    ts_error(
        code,
        format!("'{modifier}' at the {start_or_end} of a type is not valid TypeScript syntax."),
    )
    .with_label(span)
    .with_help(format!("Did you mean to write '{suggested_type}'?"))
}

/// JSDoc types can only be used inside documentation comments.(8020)
#[cold]
pub fn jsdoc_type(span: Span) -> OxcDiagnostic {
    ts_error("8020", "JSDoc types can only be used inside documentation comments.").with_label(span)
}

#[cold]
pub fn not_allowed_namespace_declaration(span: Span) -> OxcDiagnostic {
    ts_error(
        "1235",
        "A namespace declaration is only allowed at the top level of a namespace or module.",
    )
    .with_label(span)
}

#[cold]
pub fn not_allowed_ambient_module_declaration(span: Span) -> OxcDiagnostic {
    ts_error("1234", "An ambient module declaration is only allowed at the top level in a file.")
        .with_label(span)
}

#[cold]
pub fn nested_ambient_module_declaration(span: Span) -> OxcDiagnostic {
    ts_error("2435", "Ambient modules cannot be nested in other modules or namespaces.")
        .with_label(span)
}

#[cold]
pub fn global_scope_augmentation_should_have_declare_modifier(span: Span) -> OxcDiagnostic {
    ts_error(
        "2670",
        "Augmentations for the global scope should have 'declare' modifier unless they appear in already ambient context.",
    )
    .with_label(span)
}

#[cold]
pub fn enum_member_must_have_initializer(span: Span) -> OxcDiagnostic {
    OxcDiagnostic::error("Enum member must have initializer.").with_label(span)
}

/// 'infer' declarations are only permitted in the 'extends' clause of a conditional type. (1338)
#[cold]
pub fn infer_declaration_only_permitted_in_extends_clause(span: Span) -> OxcDiagnostic {
    ts_error(
        "1338",
        "'infer' declarations are only permitted in the 'extends' clause of a conditional type.",
    )
    .with_label(span)
}

/// - Abstract properties can only appear within an abstract class. (1253)
/// - Abstract methods can only appear within an abstract class. (1244)
#[cold]
pub fn abstract_elem_in_concrete_class(is_property: bool, span: Span) -> OxcDiagnostic {
    let (code, elem_kind) = if is_property { ("1253", "properties") } else { ("1244", "methods") };
    ts_error(code, format!("Abstract {elem_kind} can only appear within an abstract class."))
        .with_label(span)
}

#[cold]
pub fn constructor_implementation_missing(span: Span) -> OxcDiagnostic {
    ts_error("2390", "Constructor implementation is missing.").with_label(span)
}

#[cold]
pub fn function_implementation_missing(span: Span) -> OxcDiagnostic {
    ts_error(
        "2391",
        "Function implementation is missing or not immediately following the declaration.",
    )
    .with_label(span)
}

/// A parameter property is only allowed in a constructor implementation.ts(2369)
#[cold]
pub fn parameter_property_only_in_constructor_impl(span: Span) -> OxcDiagnostic {
    ts_error("2369", "A parameter property is only allowed in a constructor implementation.")
        .with_label(span)
}

/// TS(1005): '{' expected. tsc reads an accessor's body as required.
#[cold]
pub fn accessor_without_body(span: Span) -> OxcDiagnostic {
    ts_error("1005", "Getters and setters must have an implementation.").with_label(span)
}

/// The left-hand side of a 'for...of' statement cannot use a type annotation. (2483)
/// The left-hand side of a 'for...in' statement cannot use a type annotation. (2404)
#[cold]
pub fn type_annotation_in_for_left(span: Span, is_for_in: bool) -> OxcDiagnostic {
    let (for_of_or_in, code) = if is_for_in { ("for...in", "2404") } else { ("for...of", "2483") };
    ts_error(
        code,
        format!(
            "The left-hand side of a '{for_of_or_in}' statement cannot use a type annotation.",
        ),
    ).with_label(span).with_help("This iterator's type will be inferred from the iterable. You can safely remove the type annotation.")
}

#[cold]
pub fn ts_export_assignment_cannot_be_used_with_other_exports(span: Span) -> OxcDiagnostic {
    ts_error("2309", "An export assignment cannot be used in a module with other exported elements")
        .with_label(span)
        .with_help("If you want to use `export =`, remove other `export`s and put all of them to the right hand value of `export =`. If you want to use `export`s, remove `export =` statement.")
}
