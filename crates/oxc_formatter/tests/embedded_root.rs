use oxc_allocator::Allocator;
use oxc_formatter::{
    ExpressionLayout, ExpressionRoot, HostSequence, JsEmbeddedIn, JsFormatOptions, JsRoot,
};
use oxc_formatter_core::{Document, FormatSession, InputKind, PrintWidth, PrinterOptions};
use oxc_span::SourceType;

fn format_expression(code: &str, without_parent: bool) -> String {
    let allocator = Allocator::default();
    let session = FormatSession::new(&allocator, InputKind::PhysicalFile);
    let root = JsRoot::Expression(ExpressionRoot {
        layout: ExpressionLayout::Bare,
        tailwind_classes: false,
        ends_at_double_brace: false,
        reads_as_statements: false,
        sequence: HostSequence::Code,
        regex_start_in_parens: false,
        in_jsx_braces: false,
        host_suffix: 0,
        without_parent,
    });
    let ir = oxc_formatter::format_to_ir(
        &session,
        code,
        SourceType::mjs(),
        JsFormatOptions::default(),
        root,
        JsEmbeddedIn::default(),
        None,
    )
    .unwrap();
    let options = PrinterOptions::default().with_print_width(PrintWidth::new(20));
    Document::new(ir.ir, Vec::new()).print(code.len(), options).unwrap().into_code()
}

#[test]
fn a_root_without_parent_indents_a_broken_binary_chain() {
    let code = "aaaaaaaaaa || bbbbbbbbbb || cccccccccc";
    assert_eq!(format_expression(code, false), "aaaaaaaaaa ||\nbbbbbbbbbb ||\ncccccccccc");
    assert_eq!(format_expression(code, true), "aaaaaaaaaa ||\n  bbbbbbbbbb ||\n  cccccccccc");
}

#[test]
fn a_host_that_reads_next_line_and_zero_width_space_as_whitespace_formats_them() {
    for space in ['\u{85}', '\u{200B}'] {
        let code = format!("let a{space}= 1");
        for wide in [false, true] {
            let allocator = Allocator::default();
            let session = FormatSession::new(&allocator, InputKind::PhysicalFile);
            let root = JsRoot::Program {
                semicolons: oxc_formatter::ProgramSemicolons::AsOptions,
                layout: oxc_formatter::ProgramLayout::Bare,
            };
            let embedded_in =
                JsEmbeddedIn { whitespace_beyond_ecmascript: wide, ..JsEmbeddedIn::default() };
            let ir = oxc_formatter::format_to_ir(
                &session,
                &code,
                SourceType::ts(),
                JsFormatOptions::default(),
                root,
                embedded_in,
                None,
            );
            assert_eq!(ir.is_ok(), wide, "{code:?}");
            if let Ok(ir) = ir {
                let printed = Document::new(ir.ir, Vec::new())
                    .print(code.len(), PrinterOptions::default())
                    .unwrap()
                    .into_code();
                assert_eq!(printed, "let a = 1;", "{code:?}");
            }
        }
    }
}
