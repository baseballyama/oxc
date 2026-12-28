use oxc_allocator::Allocator;
use oxc_parser::Source;
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

fn semantic_errors(source: &str, source_type: SourceType) -> Vec<String> {
    let allocator = Allocator::default();
    let parsed = Source::from_str(source, source_type, &allocator).parse();
    assert!(!parsed.fatal_error, "{source}");
    let built = SemanticBuilder::new_compiler().build(allocator.alloc(parsed.program));
    built.diagnostics.iter().map(ToString::to_string).collect()
}

#[test]
fn a_declare_function_as_a_body_is_not_a_function_declaration_there() {
    for source_type in [SourceType::ts(), SourceType::ts().with_module(true)] {
        for source in [
            "if (1) declare function f();",
            "if (1) ; else declare function f();",
            "label: declare function f();",
            "while (0) declare function f();",
        ] {
            assert_eq!(semantic_errors(source, source_type), [] as [String; 0], "{source}");
        }
        assert_eq!(
            semantic_errors("while (0) function f() {}", source_type),
            ["Invalid function declaration"]
        );
    }
}
