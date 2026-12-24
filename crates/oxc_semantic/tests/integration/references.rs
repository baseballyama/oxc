use oxc_allocator::Allocator;
use oxc_parser::Source;
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

/// The syntax errors of `source`, a module, and how many references the analysis records.
fn analyzed(source: &str, references: bool) -> (Vec<String>, usize) {
    let allocator = Allocator::default();
    let parsed = Source::from_str(source, SourceType::mjs(), &allocator).parse();
    assert!(parsed.diagnostics.is_empty(), "{source}");
    let program = allocator.alloc(parsed.program);
    let built = SemanticBuilder::new()
        .with_check_syntax_error(true)
        .with_references(references)
        .build(program);
    let errors = built.diagnostics.errors().map(|error| error.message.to_string()).collect();
    (errors, built.semantic.scoping().references_len())
}

#[test]
fn without_references_the_syntax_errors_are_the_same() {
    for source in [
        "arguments = 1;",
        "eval += 1;",
        "[eval] = [1];",
        "({ arguments } = {});",
        "for (arguments of []);",
        "f(arguments, eval);",
        "({ [eval]: a } = {});",
        "export { missing };",
        "let present; export { present };",
        "{ var hoisted; } export { hoisted };",
        "{ function scoped() {} } export { scoped };",
        "import { imported } from 'm'; export { imported };",
    ] {
        let (with, recorded) = analyzed(source, true);
        let (without, unrecorded) = analyzed(source, false);
        assert_eq!(with, without, "{source}");
        assert!(recorded > 0 || source.starts_with("export"), "{source}");
        assert_eq!(unrecorded, 0, "{source}");
    }
}

#[test]
fn without_references_an_assigned_eval_or_arguments_is_an_error() {
    assert_eq!(analyzed("arguments = 1;", false).0.len(), 1);
    assert_eq!(analyzed("[eval] = [1];", false).0.len(), 1);
    assert_eq!(analyzed("f(arguments, eval);", false).0, Vec::<String>::new());
}

#[test]
fn without_references_an_undeclared_export_is_an_error() {
    assert_eq!(analyzed("export { missing };", false).0.len(), 1);
    assert_eq!(analyzed("let present; export { present };", false).0, Vec::<String>::new());
}
