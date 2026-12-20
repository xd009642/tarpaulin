use crate::source_analysis::prelude::*;
use syn::parse_file;
use test_log::test;

#[test]
fn logical_lines_let_bindings() {
    let config = Config::default();
    let mut analysis = SourceAnalysis::new();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo() {
            let x
                  =
                    5;
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert_eq!(lines.logical_lines.get(&3).copied(), Some(2));
    assert_eq!(lines.logical_lines.get(&4).copied(), Some(2));

    let ctx = Context {
        config: &config,
        file_contents: "fn foo() {
        let x = (0..15).iter()
            .filter(|x| {
                if x % 3 == 0 {
                    true
                } else {
                    false
                }
            })
            .cloned()
            .collect::<Vec<u32>>();
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.logical_lines.contains_key(&4));
    assert!(!lines.logical_lines.contains_key(&5));
    assert!(!lines.logical_lines.contains_key(&6));
    assert!(!lines.logical_lines.contains_key(&7));
    assert!(!lines.logical_lines.contains_key(&8));
    assert!(!lines.logical_lines.contains_key(&9));
    assert!(!lines.logical_lines.contains_key(&10));
    assert!(!lines.logical_lines.contains_key(&11));
}

/// Wrapping a let binding must not change whether its initializer is ignored.
#[test]
fn let_initializer_macro_filtering() {
    for (expr, ignored) in [
        ("todo!()", true),
        ("unimplemented!()", true),
        ("line!()", false),
    ] {
        for (separator, line) in [(" ", 2), ("\n        ", 3)] {
            let source = format!("fn f() {{\n    let x: u32 ={separator}{expr};\n}}");
            let lines = analyse_source(&source);
            assert_eq!(lines.should_ignore(line), ignored, "{source}");
        }
    }
}

/// The binding still executes when it shares a line with an unreachable
/// fallback or a struct literal whose fields need no separate coverage.
#[test]
fn single_line_let_keeps_reachable_bindings() {
    let lines = analyse_source(
        "struct Point { x: u32 }
        fn point(input: Option<u32>) -> Point {
            let Some(x) = input else { unreachable!() };
            let point = Point { x };
            point
        }",
    );
    assert!(!lines.should_ignore(3));
    assert!(!lines.should_ignore(4));
}

#[test]
fn match_pattern_logical_lines() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo(num: i32) -> bool {
            match num {
            1
            | 3
            | 5
            | 7
            | 9 => {
                true
                },
            _ => false,
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert_eq!(lines.logical_lines.get(&4), Some(&3));
    assert_eq!(lines.logical_lines.get(&5), Some(&3));
    assert_eq!(lines.logical_lines.get(&6), Some(&3));
    assert_eq!(lines.logical_lines.get(&7), Some(&3));
    assert_ne!(lines.logical_lines.get(&8), Some(&3));
}

// Rule under test: the opening brace line of a match arm's block body
// (`pat => {` where the body starts on a later line) must be ignored iff the
// pattern is inert — no name binding, no guard, and no other arm sharing that
// line. Inert patterns (wildcard, literal, or-of-literals, tuple-struct of
// wildcards, ...) produce no MIR instruction anchored to the brace, so LLVM
// emits no coverage region there; without the ignore, force-covered generic
// fns report the brace line as uncovered.

#[test]
fn match_arm_block_brace_ignored_literal_pattern() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo<S>() -> bool {
    match true {
        true => {
            true
        }
        false => {
            false
        },
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    // L3: `true => {`, L6: `false => {` — both must be ignored & not covered.
    assert!(lines.should_ignore(3));
    assert!(!lines.is_force_covered(3));
    assert!(lines.should_ignore(6));
    assert!(!lines.is_force_covered(6));
    // Arm bodies must remain covered.
    assert!(!lines.should_ignore(4));
    assert!(!lines.should_ignore(7));
}

#[test]
fn match_arm_block_brace_ignored_wildcard() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo<S>() -> bool {
    match true {
        _ => {
            true
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.should_ignore(3));
    assert!(!lines.is_force_covered(3));
    assert!(!lines.should_ignore(4));
}

#[test]
fn match_arm_block_brace_ignored_or_pattern_of_literals() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo<S>(n: u32) -> u32 {
    match n {
        1 | 2 | 3 => {
            10
        }
        _ => {
            0
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.should_ignore(3));
    assert!(!lines.is_force_covered(3));
    assert!(lines.should_ignore(6));
    assert!(!lines.is_force_covered(6));
}

#[test]
fn match_arm_block_brace_ignored_or_pattern_of_differing_idents() {
    // `OP_TEXT | OP_BINARY` — two Pat::Ident with different names. An
    // or-pattern requires every alternative to bind the same set of names,
    // so the differing names rule them both out as bindings — they must be
    // constants or unit variants (inert). The fix treats the arm as inert
    // without needing type resolution.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "const OP_TEXT: u8 = 1;
const OP_BINARY: u8 = 2;
fn foo<S>(n: u8) -> bool {
    match n {
        OP_TEXT | OP_BINARY => {
            true
        }
        _ => false,
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    // L5: `OP_TEXT | OP_BINARY => {` — must be ignored.
    assert!(lines.should_ignore(5));
    assert!(!lines.is_force_covered(5));
}

#[test]
fn match_arm_brace_not_ignored_same_name_or_pattern() {
    // `x | x` is a uniform single-name or-pattern — syntactically could be a
    // binding, so conservative treatment applies (not inert). Pathological
    // but well-defined; the fix must NOT ignore it.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo<S>(x: u32) -> u32 {
    match x {
        x | x => {
            x
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.should_ignore(3));
}

#[test]
fn match_arm_block_brace_ignored_tuple_struct_inert() {
    // `Some(_)` binds nothing — inert. Same pattern MIR-wise as `_`: no
    // StorageLive on a binding, so no region anchored to the brace.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo<S>(o: Option<u32>) -> u32 {
    match o {
        Some(_) => {
            1
        }
        None => {
            0
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    // `Some(_)` — inert, must be ignored.
    assert!(lines.should_ignore(3));
    assert!(!lines.is_force_covered(3));
    // `None` parses as Pat::Ident in syn. The uppercase-start heuristic
    // classifies it as a path (unit variant), so the arm is inert.
    assert!(lines.should_ignore(6));
    assert!(!lines.is_force_covered(6));
}

#[test]
fn match_arm_block_brace_ignored_screaming_snake_const() {
    // `OP_TEXT` parses as Pat::Ident in syn. The uppercase-start heuristic
    // classifies it as a path (constant), so the arm is inert.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "const OP_TEXT: u8 = 1;
fn foo<S>(n: u8) -> bool {
    match n {
        OP_TEXT => {
            true
        }
        _ => false,
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.should_ignore(4));
    assert!(!lines.is_force_covered(4));
}

#[test]
fn match_arm_brace_same_line_as_body_not_ignored() {
    // `_ => { body }` on one line — brace line is also statement line, so the
    // `fs > brace_line` guard in the fix must prevent ignoring it.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo<S>() -> bool {
    match true {
        _ => { true }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.should_ignore(3));
}

#[test]
fn match_arm_brace_not_ignored_with_binding() {
    // `a =>` — binding introduces StorageLive/Dead pair anchored to the arm's
    // scope; LLVM emits a region on the brace line naturally. Ignoring would
    // suppress a real signal, so the fix must leave binding arms alone.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo<S>(x: bool) -> bool {
    match x {
        a => {
            a
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.should_ignore(3));
}

#[test]
fn match_arm_brace_not_ignored_with_binding_in_tuple_struct() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo<S>(o: Option<u32>) -> u32 {
    match o {
        Some(x) => {
            x
        }
        None => {
            0
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    // `Some(x)` binds x — not inert.
    assert!(!lines.should_ignore(3));
}

#[test]
fn match_arm_brace_not_ignored_with_guard() {
    // Guard expression has its own coverage probe and executes unconditionally
    // for matching arms; the brace line is part of that execution path.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo<S>(x: u32) -> u32 {
    match x {
        _ if x > 0 => {
            1
        }
        _ => {
            0
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    // Guarded arm on L3 — must not be ignored.
    assert!(!lines.should_ignore(3));
    // Second arm (no guard, inert) — still ignored.
    assert!(lines.should_ignore(6));
}

#[test]
fn match_arm_brace_not_ignored_shared_row() {
    // Sibling arm with a non-block body sits on the same row as the next
    // arm's opening brace. That row carries executable content from the
    // sibling; ignoring it would lose the sibling's coverage signal.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo<S>(n: u32) -> u32 {
    match n {
        1 => 10, _ => {
            0
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    // L3 holds `1 => 10, _ => {` — the `1 => 10,` tail expression is
    // executable content, so the row must not be ignored.
    assert!(!lines.should_ignore(3));
}

#[test]
fn match_arm_brace_not_ignored_in_monomorphic_fn() {
    // Same inert pattern as `match_arm_block_brace_ignored_wildcard`, but the
    // enclosing fn is not generic → not force-covered → LLVM emits a region
    // on the brace line normally, so the fix must NOT ignore it.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo() -> bool {
    match true {
        _ => {
            true
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.should_ignore(3));
}

#[test]
fn match_arm_header_ignored_when_split_across_lines() {
    // Unusual but legal: pattern, `=>`, and `{` each on their own line.
    // LLVM only anchors a region to the body's first statement, so every
    // row of the arm header (pattern + arrow + brace) misses force-cover
    // and must be ignored, not just the brace row.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo<S>() -> bool {
    match true {
        _
        =>
        {
            true
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    // L3 `_` and L4 `=>` — must be ignored via the header-range fix.
    assert!(lines.should_ignore(3));
    assert!(!lines.is_force_covered(3));
    assert!(lines.should_ignore(4));
    assert!(!lines.is_force_covered(4));
    // L5 `{` — ignored by find_ignorable_lines anyway; checked for consistency.
    assert!(lines.should_ignore(5));
    // L6 `true` — body content, must remain coverable.
    assert!(!lines.should_ignore(6));
}

#[test]
fn match_arm_header_ignored_before_split_guard() {
    // Guarded inert arm with pattern on its own line and `if cond` on the
    // next. The guard expression carries its own coverage region, but the
    // pattern row does not; ignore only the rows up to (not including) the
    // guard.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo<S>(x: u32) -> u32 {
    match x {
        _
        if x > 0 => {
            1
        }
        _ => 0,
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    // L3 `_` — pattern on its own row, ignored.
    assert!(lines.should_ignore(3));
    assert!(!lines.is_force_covered(3));
    // L4 `if x > 0 => {` — guard row, coverable via its region.
    assert!(!lines.should_ignore(4));
    assert_eq!(analysis.lines.normalise(ctx.file, 4).1, 4);
}

// Rule under test: the `loop` keyword line must be ignored in force-covered
// fns (generic/inline/generic impl method) because LLVM does not anchor a
// coverage region to it, and force-cover would otherwise report it as a miss.
// In non-force-covered fns the line is covered normally by instrumentation,
// so the fix must NOT ignore it there.

#[test]
fn loop_line_ignored_in_generic_fn() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "pub fn generic_looper<T>() {
    loop {
        if true {
            return;
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    // L2: `loop {` must be ignored in the generic fn.
    assert!(lines.should_ignore(2));
    assert!(!lines.is_force_covered(2));
    // Body lines remain coverable.
    assert!(!lines.should_ignore(3));
    assert!(!lines.should_ignore(4));
}

#[test]
fn loop_line_not_ignored_in_monomorphic_fn() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "pub fn mono_looper() {
    loop {
        if true {
            return;
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    // Non-generic fn: `loop {` on L2 is covered normally — must not be ignored.
    assert!(!lines.should_ignore(2));
}

#[test]
fn loop_line_ignored_in_generic_impl_method() {
    // `impl<T> Foo<T>` marks all its methods as force-covered, even when the
    // method itself has no generics. The loop line inside such a method must
    // be ignored too.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "struct Foo<T>(T);
impl<T> Foo<T> {
    pub fn looper(&self) {
        loop {
            if true {
                return;
            }
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    // L4: `loop {` inside an impl<T> method — force-covered, must be ignored.
    assert!(lines.should_ignore(4));
    assert!(!lines.is_force_covered(4));
}

#[test]
fn loop_line_ignored_in_inline_fn() {
    // Inline fns are also force-covered by tarpaulin.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "#[inline]
pub fn inline_looper() {
    loop {
        if true {
            return;
        }
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.should_ignore(3));
}

#[test]
fn loop_line_not_ignored_when_body_on_same_line() {
    // `loop { return }` on one line — ignoring the line would swallow the
    // statement's coverage. The first-statement-line guard must block this.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "pub fn generic_looper<T>() {
    loop { return; }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    // L2: `loop { return; }` carries executable content, must not be ignored.
    assert!(!lines.should_ignore(2));
}

#[test]
fn loop_line_not_ignored_for_while_or_for() {
    // The fix targets `loop` only. `while` and `for` have their own loop
    // condition / iterator expressions that LLVM anchors regions to, and this
    // branch of `visit_*` does not call the force-cover helper.
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "pub fn generic_while<T>() {
    while true {
        return;
    }
}
pub fn generic_for<T>() {
    for _ in 0..1 {
        return;
    }
}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.should_ignore(2));
    assert!(!lines.should_ignore(7));
}

#[test]
fn line_analysis_works() {
    let mut la = LineAnalysis::new();
    assert!(!la.should_ignore(0));
    assert!(!la.should_ignore(10));

    la.add_to_ignore([3, 4, 10]);
    assert!(la.should_ignore(3));
    assert!(la.should_ignore(4));
    assert!(la.should_ignore(10));
    assert!(!la.should_ignore(1));
}

#[test]
fn filter_str_literals() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn test() {
            writeln!(#\"test
                     \ttest
                     \ttest\"#);
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert_eq!(lines.logical_lines[&3], 2);
    assert_eq!(lines.logical_lines[&4], 2);

    let ctx = Context {
        config: &config,
        file_contents: "fn test() {
            write(\"test
                  test
                  test\");
        }
        fn write(s:&str){}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.len() > 1);
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(4)));

    let ctx = Context {
        config: &config,
        file_contents: "

            fn test() {
                writeln!(
                    #\"test\"#
                    );
            }
        ",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert_eq!(lines.logical_lines[&5], 4);
    assert_eq!(lines.logical_lines[&6], 4);
}

#[test]
fn filter_struct_members() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "#[derive(Debug)]\npub struct Struct {\npub i: i32,\nj:String,\n}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());

    assert!(lines.ignore.len() > 3);
    assert!(lines.ignore.contains(&Lines::Line(1)));
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(4)));

    let ctx = Context {
        config: &config,
        file_contents: "#[derive(Debug)]\npub struct Struct (\n i32\n);",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());

    assert!(!lines.ignore.is_empty());
    assert!(lines.ignore.contains(&Lines::Line(3)));
}

#[test]
fn filter_enum_members() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "#[derive(Debug)]\npub enum E {\nI1,\nI2(u32),\nI3{\nx:u32,\n},\n}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());

    assert!(lines.ignore.len() > 3);
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(5)));
    assert!(lines.ignore.contains(&Lines::Line(6)));
    assert!(lines.ignore.contains(&Lines::Line(7)));
}

#[test]
fn filter_struct_consts() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "struct T{x:String, y:i32}
            fn test()-> T {
                T{
                    x:String::from(\"hello\"), //function call should be covered
                    y:4,
                }
            }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(5)));
}

#[test]
fn filter_unreachable_unchecked() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn test() {
                core::hint::unreachable_unchecked();
            }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(2)));
}

#[test]
fn filter_loop_attr() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn test() {
                #[allow(clippy::option_unwrap_used)]
                loop {
                }
                #[allow(clippy::option_unwrap_used)]
                for i in 0..10 {
                }
                #[allow(clippy::option_unwrap_used)]
                while true {
                }
            }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(2)));
    assert!(lines.ignore.contains(&Lines::Line(5)));
    assert!(lines.ignore.contains(&Lines::Line(8)));
}

#[test]
fn filter_mods() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "mod foo {\nfn double(x:i32)->i32 {\n x*2\n}\n}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(3)));

    let ctx = Context {
        config: &config,
        file_contents: "mod foo;",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(1)));

    let ctx = Context {
        config: &config,
        file_contents: "mod foo{}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(1)));
}

#[test]
fn filter_macros() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "\n\nfn unused() {\nunimplemented!();\n}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());

    // Braces should be ignored so number could be higher
    assert!(!lines.ignore.is_empty());
    assert!(lines.ignore.contains(&Lines::Line(4)));
    let ctx = Context {
        config: &config,
        file_contents: "\n\nfn unused() {\nunreachable!();\n}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.is_empty());
    assert!(lines.ignore.contains(&Lines::Line(4)));

    let ctx = Context {
        config: &config,
        file_contents: "fn unreachable_match(x: u32) -> u32 {
            match x {
                1 => 5,
                2 => 7,
                _ => unreachable!(),
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(5)));

    let ctx = Context {
        config: &config,
        file_contents: "fn unused() {\nprintln!(\"text\");\n}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(2)));
}

#[test]
fn filter_tests() {
    let mut config = Config::default();
    config.set_include_tests(true);
    let mut igconfig = Config::default();
    igconfig.set_include_tests(false);

    let ctx = Context {
        config: &config,
        file_contents: "#[cfg(test)]
            mod tests {
                fn boo(){
                    assert!(true);
                }\n}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(4)));

    let ctx = Context {
        config: &igconfig,
        file_contents: "#[cfg(test)]
            mod tests {
                fn boo(){
                    assert!(true);
                }\n}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(4)));

    let ctx = Context {
        config: &config,
        file_contents: "#[test]\nfn mytest() { \n assert!(true);\n}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(2)));
    assert!(!lines.ignore.contains(&Lines::Line(3)));

    tracing::trace!("Starting new analysis");
    let ctx = Context {
        config: &igconfig,
        file_contents: "#[test]\nfn mytest() { \n assert!(true);\n}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(2)));
    assert!(lines.ignore.contains(&Lines::Line(3)));
}

#[test]
fn filter_nonstd_tests() {
    let mut igconfig = Config::default();
    igconfig.set_include_tests(false);

    let ctx = Context {
        config: &igconfig,
        file_contents: "#[cfg(test)]
            mod tests {
                #[tokio::test(worker_threads = 1)]
                fn boo(){
                    assert!(true);
                }
            }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(5)));

    let ctx = Context {
        config: &igconfig,
        file_contents: "#[tokio::test(worker_threads = 1)]
                fn boo(){
                    assert!(true);
                }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(3)));

    let ctx = Context {
        config: &igconfig,
        file_contents: "#[some_fancy_crate::test]
                fn boo(){
                    assert!(true);
                }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(3)));

    let ctx = Context {
        config: &igconfig,
        file_contents: "#[some_fancy_crate::marker_test]
                fn boo(){
                    assert!(true);
                }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(3)));
}

#[test]
fn include_nonstd_tests() {
    let mut config = Config::default();
    config.set_include_tests(true);

    let ctx = Context {
        config: &config,
        file_contents: "#[cfg(test)]
            mod tests {
                #[tokio::test(worker_threads = 1)]
                fn boo(){
                    assert!(true);
                }
            }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(5)));

    let ctx = Context {
        config: &config,
        file_contents: "#[tokio::test(worker_threads = 1)]
                fn boo(){
                    assert!(true);
                }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(3)));

    let ctx = Context {
        config: &config,
        file_contents: "#[some_fancy_crate::test]
                fn boo(){
                    assert!(true);
                }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(3)));
}

/// Test macros with names ending in `test` follow the same inclusion rules as `#[test]`.
#[test]
fn include_tests_with_custom_attributes() {
    for include in [false, true] {
        let mut config = Config::default();
        config.set_include_tests(include);
        for attr in ["rstest", "wasm_bindgen_test", "rstest::rstest"] {
            let source = format!("#[{attr}]\nfn example() {{\n    assert!(true);\n}}");
            let lines = analyse_source_with_config(&source, &config);
            assert_eq!(
                lines.should_ignore(3),
                !include,
                "{attr}, include_tests={include}"
            );
        }
    }

    let source = "#[rstest]\n#[ignore]\nfn example() {\n    assert!(true);\n}";
    let mut config = Config::default();
    config.set_include_tests(true);
    assert!(analyse_source_with_config(source, &config).should_ignore(4));
    config.run_ignored = true;
    assert!(!analyse_source_with_config(source, &config).should_ignore(4));
}

#[test]
fn filter_test_utilities() {
    let mut config = Config::default();
    config.set_include_tests(false);

    let ctx = Context {
        config: &config,
        file_contents: "trait Thing {
            #[cfg(test)]
            fn boo(){
                assert!(true);
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(2)));
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(4)));

    let mut config = Config::default();
    config.set_include_tests(true);

    let ctx = Context {
        config: &config,
        file_contents: "trait Thing {
            #[cfg(test)]
            fn boo(){
                assert!(true);
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(3)));
    assert!(!lines.ignore.contains(&Lines::Line(4)));
}

#[test]
fn filter_where() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn boop<T>() -> T  where T:Default {
            T::default()
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(1)));

    let ctx = Context {
        config: &config,
        file_contents: "fn boop<T>() -> T
            where T:Default {
                T::default()
            }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(2)));

    let ctx = Context {
        config: &config,
        file_contents: "trait foof {
            fn boop<T>() -> T
            where T:Default {
                T::default()
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(3)));
}

#[test]
fn filter_derives() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "#[derive(Debug)]\nstruct T;",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(1)));

    let ctx = Context {
        config: &config,
        file_contents: "\n#[derive(Copy, Eq)]\nunion x { x:i32, y:f32}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(2)));
}

#[test]
fn filter_unsafe() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn unsafe_fn() {\n let x=1;\nunsafe {\nprintln!(\"{}\", x);\n}\n}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(!lines.ignore.contains(&Lines::Line(4)));

    let ctx = Context {
        config: &config,
        file_contents: "fn unsafe_fn() {\n let x=1;\nunsafe {println!(\"{}\", x);}\n}",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(3)));
}

/// Moving the closing brace onto the expression's line must keep the expression
/// in coverage, even when the entire generic function fits on one line.
#[test]
fn cover_generic_fn_body_through_closing_line() {
    let lines = analyse_source(
        "fn one_line<T>(x: T) -> T { x }
        fn two_lines<T>(x: T) -> T {
            x }
        fn three_lines<T>(x: T) -> T {
            x
        }",
    );

    for line in [1, 3, 5] {
        assert!(!lines.should_ignore(line), "line {line} contains code");
        assert!(
            lines.is_force_covered(line),
            "line {line} should be covered"
        );
    }
    assert!(!lines.is_force_covered(6));
}

#[test]
fn cover_generic_impl_methods() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "struct GenericStruct<T>(T);
        impl<T> GenericStruct<T> {
            fn hw(&self) {
                println!(\"hello world\");
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.is_force_covered(3));
    assert!(lines.is_force_covered(4));

    let ctx = Context {
        config: &config,
        file_contents: "struct GenericStruct<T>{v:Vec<T>}
        impl<T> Default for GenericStruct<T> {
            fn default() -> Self {
                T {
                    v: vec![],
                }
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.is_force_covered(5));
}

#[test]
fn cover_default_trait_methods() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "trait Thing {
            fn hw(&self) {
                println!(\"hello world\");
                }
            }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.is_force_covered(2));
    assert!(lines.is_force_covered(3));
}

/// Syn 3 accepts the current const-trait spelling as verbatim items, allowing
/// source analysis to continue past syntax that Syn 2 rejected outright.
#[test]
fn accepts_const_trait_syntax() {
    let config = Config::default();
    let source = "const trait Identity {
        fn identity(self) -> Self;
    }

    struct Value;

    const impl Identity for Value {
        fn identity(self) -> Self { self }
    }

    fn after_const_impl() {}";
    let ctx = Context {
        config: &config,
        file_contents: source,
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(source).expect("Syn 3 should accept const traits and const impls");
    assert!(matches!(parser.items[0], Item::Verbatim(_)));
    assert!(matches!(parser.items[2], Item::Verbatim(_)));
    assert!(matches!(parser.items[3], Item::Fn(_)));

    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
}

/// Nightly specialization and negative impl syntax must remain structured
/// impl items so source analysis can inspect their bodies and trait paths.
#[test]
fn accepts_impl_modifiers() {
    let source = "default impl Identity for Value {
        fn identity(self) -> Self { self }
    }

    impl !Marker for Value {}";
    let parser = parse_file(source).expect("Syn 3 should accept nightly impl modifiers");

    let Item::Impl(default_impl) = &parser.items[0] else {
        panic!("specialization should parse as an impl item");
    };
    assert!(default_impl.modifiers.defaultness.is_some());

    let Item::Impl(negative_impl) = &parser.items[1] else {
        panic!("negative implementation should parse as an impl item");
    };
    assert!(negative_impl.modifiers.polarity.is_some());
}

/// Explicitly safe functions and statics in an unsafe extern block must parse
/// as safe foreign items rather than opaque tokens.
#[test]
fn accepts_explicitly_safe_foreign_items() {
    let source = "unsafe extern \"C\" {
        safe fn read_value() -> u8;
        safe static VALUE: u8;
    }";
    let parser = parse_file(source).expect("Syn 3 should accept explicitly safe foreign items");
    let Item::ForeignMod(foreign) = &parser.items[0] else {
        panic!("extern block should parse as a foreign module");
    };

    assert!(matches!(
        &foreign.items[0],
        ForeignItem::Fn(function) if matches!(function.sig.safety, Safety::Safe(_))
    ));
    assert!(matches!(
        &foreign.items[1],
        ForeignItem::Static(item) if matches!(item.safety, Safety::Safe(_))
    ));
}

#[test]
fn cover_impl_trait_generic_fns() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn bloop(t: impl std::io::Read) -> usize {
                t.bytes().count()
            }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.is_force_covered(1));
    assert!(lines.is_force_covered(2));
}

#[test]
fn filter_method_args() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "struct Thing;
        impl Thing{
            fn hw(&self, name: &str) {
                println!(\"hello {}\", name);
            }                                           //5
        }

        fn get_name() -> String {
            return \"Daniel\".to_string()
        }                                               //10

        fn main() {
            let s=Thing{};
            s.hw(
                \"Paul\"                                //15
            );

            s.hw(
                &get_name()
            );                                          //20
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(15)));
    assert!(!lines.ignore.contains(&Lines::Line(19)));
}

#[test]
fn filter_use_statements() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "use std::collections::HashMap;
        use std::{ffi::CString, os::raw::c_char};",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(1)));
    assert!(lines.ignore.contains(&Lines::Line(2)));
}

#[test]
fn include_inline_fns() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "#[inline]
            fn inline_func() {
                // I shouldn't be covered
                println!(\"I should\");
                /*
                 None of us should
                 */
                println!(\"But I will\");
            }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.is_force_covered(3));
    assert!(lines.is_force_covered(4));
    assert!(!lines.is_force_covered(5));
    assert!(!lines.is_force_covered(6));
    assert!(!lines.is_force_covered(7));
    assert!(lines.is_force_covered(8));
}

#[test]
fn cover_callable_noargs() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn foo() {
                std::ptr::null::<i32>();
            }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(2)));
}

#[test]
fn filter_closure_contents() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn inline_func() {
                (0..0).iter().foreach(|x| {
                    unreachable!();
                    });
            }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(3)));
}

/// Source analysis should keep the same branch that rustc builds with or
/// without `--cfg=tarpaulin`. The explicit coverage exclusion is independent.
#[test]
fn avoid_cfg_tarpaulin_selects_the_complementary_branch() {
    let source = "#[cfg(tarpaulin)]
        mod enabled {
            fn f() { work(); }
        }
        #[cfg(not(tarpaulin))]
        mod disabled {
            fn g() { work(); }
        }
        #[cfg(tarpaulin)]
        fn enabled_fn() { work(); }
        #[cfg(not(tarpaulin))]
        fn disabled_fn() { work(); }
        #[cfg(not(tarpaulin_include))]
        fn excluded() { work(); }";

    for avoid in [false, true] {
        let mut config = Config::default();
        config.avoid_cfg_tarpaulin = avoid;
        let lines = analyse_source_with_config(source, &config);
        assert_eq!(lines.should_ignore(3), avoid);
        assert_eq!(lines.should_ignore(7), !avoid);
        assert_eq!(lines.should_ignore(10), avoid);
        assert_eq!(lines.should_ignore(12), !avoid);
        assert!(lines.should_ignore(14));
    }
}

#[test]
fn tarpaulin_skip_attr() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "#[cfg(not(tarpaulin_include))]
            fn skipped() {
                println!(\"Hello world\");
            }

        #[cfg_attr(tarpaulin, not_a_thing)]
        fn covered() {
            println!(\"hell world\");
        }

        #[cfg(not(tarpaulin))]
        fn uncovered() {
            println!(\"goodbye world\");
        }

        #[tarpaulin::skip]
        fn uncovered2() {
            println!(\"oof\");
        }

        #[no_coverage]
        fn uncovered3() {
            println!(\"zombie lincoln\");
        }

        #[cfg_attr(tarpaulin, no_coverage)]
        fn uncovered4() {
            println!(\"zombie lincoln\");
        }

        #[coverage(off)]
        fn uncovered5() {
            println!(\"zombie lincoln\");
        }

        #[cfg_attr(tarpaulin, coverage(off))]
        fn uncovered6() {
            println!(\"zombie lincoln\");
        }
        ",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(2)));
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(!lines.ignore.contains(&Lines::Line(7)));
    assert!(!lines.ignore.contains(&Lines::Line(8)));
    assert!(lines.ignore.contains(&Lines::Line(12)));
    assert!(lines.ignore.contains(&Lines::Line(13)));
    assert!(lines.ignore.contains(&Lines::Line(17)));
    assert!(lines.ignore.contains(&Lines::Line(18)));
    assert!(lines.ignore.contains(&Lines::Line(22)));
    assert!(lines.ignore.contains(&Lines::Line(23)));
    assert!(lines.ignore.contains(&Lines::Line(27)));
    assert!(lines.ignore.contains(&Lines::Line(28)));
    assert!(lines.ignore.contains(&Lines::Line(32)));
    assert!(lines.ignore.contains(&Lines::Line(33)));
    assert!(lines.ignore.contains(&Lines::Line(37)));
    assert!(lines.ignore.contains(&Lines::Line(38)));

    let ctx = Context {
        config: &config,
        file_contents: "#[cfg(not(tarpaulin_include))]
        mod ignore_all {
            fn skipped() {
                println!(\"Hello world\");
            }

            #[cfg_attr(tarpaulin, not_a_thing)]
            fn covered() {
                println!(\"hell world\");
            }
        }
        ",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(8)));
    assert!(lines.ignore.contains(&Lines::Line(9)));
}

#[test]
fn tarpaulin_skip_trait_attrs() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "#[cfg(not(tarpaulin_include))]
            trait Foo {
                fn bar() {
                    println!(\"Hello world\");
                }


                fn not_covered() {
                    println!(\"hell world\");
                }
            }
        ",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(8)));
    assert!(lines.ignore.contains(&Lines::Line(9)));

    let ctx = Context {
        config: &config,
        file_contents: "trait Foo {
                fn bar() {
                    println!(\"Hello world\");
                }

                #[tarpaulin::skip]
                fn not_covered() {
                    println!(\"hell world\");
                }
            }
        ",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(2)));
    assert!(!lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(7)));
    assert!(lines.ignore.contains(&Lines::Line(8)));
}

#[test]
fn tarpaulin_skip_impl_attrs() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "struct Foo;
            #[tarpaulin::skip]
            impl Foo {
                fn bar() {
                    println!(\"Hello world\");
                }


                fn not_covered() {
                    println!(\"hell world\");
                }
            }
        ",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(5)));
    assert!(lines.ignore.contains(&Lines::Line(9)));
    assert!(lines.ignore.contains(&Lines::Line(10)));

    let ctx = Context {
        config: &config,
        file_contents: "struct Foo;
            impl Foo {
                fn bar() {
                    println!(\"Hello world\");
                }


                #[cfg(not(tarpaulin_include))]
                fn not_covered() {
                    println!(\"hell world\");
                }
            }
        ",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(3)));
    assert!(!lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(9)));
    assert!(lines.ignore.contains(&Lines::Line(10)));
}

#[test]
fn filter_block_contents() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn unreachable_match(x: u32) -> u32 {
            match x {
                1 => 5,
                2 => 7,
                #[test]
                _ => {
                    unreachable!();
                },
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(5)));
    assert!(lines.ignore.contains(&Lines::Line(7)));
}

#[test]
fn filter_consts() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn boo() {
        const x: u32 = 3;
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(2)));
}

#[test]
fn optional_panic_ignore() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn unreachable_match(x: u32) -> u32 {
            assert_eq!(x, 0);
            debug_assert!(x != 3419);
            match x {
                1 => 5,
                2 => 7,
                _ => panic!(),
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(2)));
    assert!(!lines.ignore.contains(&Lines::Line(3)));
    assert!(!lines.ignore.contains(&Lines::Line(7)));

    let mut config = Config::default();
    config.ignore_panics = true;
    let ctx = Context {
        config: &config,
        file_contents: "fn unreachable_match(x: u32) -> u32 {
            assert_eq!(x, 0);
            debug_assert!(x != 3419);
            match x {
                1 => 5,
                2 => 7,
                _ => panic!(),
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(2)));
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(7)));
}

#[test]
fn filter_nested_blocks() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn block() {
            {
                loop {
                    for i in 1..2 {
                        if false {
                            while let Some(x) = Some(6) {
                                while false {
                                    if let Ok(y) = Ok(4) {
                                        unreachable!();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(9)));
}

#[test]
fn filter_multi_line_decls() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn print_it(x:u32,
            y:u32,
            z:u32) {
            println!(\"{}:{}:{}\",x,y,z);
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(2)));
    assert!(lines.ignore.contains(&Lines::Line(3)));

    let ctx = Context {
        config: &config,
        file_contents: "struct Boo;
        impl Boo {
            fn print_it(x:u32,
                y:u32,
                z:u32) {
                println!(\"{}:{}:{}\",x,y,z);
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(5)));

    let ctx = Context {
        config: &config,
        file_contents: "trait Boo {
            fn print_it(x:u32,
                y:u32,
                z:u32) {
                println!(\"{}:{}:{}\",x,y,z);
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(4)));
}

fn analyse_source(file_contents: &str) -> LineAnalysis {
    analyse_source_with_config(file_contents, &Config::default())
}

fn analyse_source_with_config(file_contents: &str, config: &Config) -> LineAnalysis {
    let ctx = Context {
        config,
        file_contents,
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let file = parse_file(file_contents).expect("parse test source");
    let mut analysis = SourceAnalysis::new();
    analysis.find_ignorable_lines(&ctx);
    analysis.process_items(&file.items, &ctx);
    analysis
        .lines
        .remove(ctx.file)
        .expect("source was analysed")
}

/// A successful pattern match still produces a value when the fallback is unreachable.
#[test]
fn unreachable_else_keeps_if_let_body() {
    let lines = analyse_source(
        "fn increment(x: Option<u32>) -> u32 {
            if let Some(v) = x {
                v + 1
            } else {
                unreachable!()
            }
        }",
    );
    for line in [1, 2, 3] {
        assert!(!lines.should_ignore(line), "line {line} is reachable");
    }
    assert!(lines.should_ignore(5));
}

/// A guard without an explicit else can fall through to the next statement.
#[test]
fn unreachable_guard_keeps_condition_and_fallthrough() {
    let lines = analyse_source(
        "fn greet(invalid: bool) {
            if invalid {
                unreachable!();
            }
            println!(\"hi\");
        }",
    );
    for line in [1, 2, 5] {
        assert!(!lines.should_ignore(line), "line {line} is reachable");
    }
    assert!(lines.should_ignore(3));
}

/// Unreachability propagates to the function when both branches are unreachable.
#[test]
fn unreachable_branches_exclude_function() {
    let lines = analyse_source(
        "fn impossible(c: bool) {
            if c {
                unreachable!();
            } else {
                unreachable!();
            }
        }",
    );
    assert!(lines.should_ignore(1));
    assert!(lines.should_ignore(2));
}

/// An unreachable branch must not remove the shared condition line from
/// coverage, even for generic functions without a monomorphisation.
#[test]
fn unreachable_branch_shares_condition_line() {
    let lines = analyse_source(
        "fn choose<T>(c: bool, value: T) -> T {
            if c { unreachable!() } else { value }
        }",
    );
    assert!(!lines.should_ignore(2));
    assert!(lines.is_force_covered(2));
}

/// A tail call to `unreachable_unchecked` excludes the function only if no branch returns.
#[test]
fn unreachable_unchecked_propagates_to_function() {
    for source in [
        "fn impossible(x: u32) -> u32 {
            let y = x + 1;
            unsafe { std::hint::unreachable_unchecked() }
        }",
        "fn impossible(c: bool) -> u32 {
            if c {
                unsafe { std::hint::unreachable_unchecked() }
            } else {
                unsafe { core::hint::unreachable_unchecked() }
            }
        }",
    ] {
        let lines = analyse_source(source);
        for line in 1..=source.lines().count() {
            assert!(lines.should_ignore(line), "line {line} in {source}");
        }
    }
}

/// An unchecked fallback must not hide the branch that returns a value.
#[test]
fn unreachable_unchecked_keeps_reachable_branch() {
    let lines = analyse_source(
        "fn value(x: Option<u32>) -> u32 {
            if let Some(v) = x {
                v
            } else {
                unsafe { std::hint::unreachable_unchecked() }
            }
        }",
    );
    for line in [1, 2, 3] {
        assert!(!lines.should_ignore(line), "line {line} is reachable");
    }
    assert!(lines.should_ignore(5));
}

#[test]
fn unreachable_propagate() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "enum Void {}
        fn empty_match(x: Void) -> u32 {
            match x {
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(2)));
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(5)));

    let ctx = Context {
        config: &config,
        file_contents: "fn foo() {
            if random() {
                loop {
                    match random() {
                        true => match void() {},
                        false => unreachable!()
                    }
                }
            } else {
                call();
            }
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(5)));
    assert!(lines.ignore.contains(&Lines::Line(6)));
    assert!(lines.ignore.contains(&Lines::Line(7)));
    assert!(lines.ignore.contains(&Lines::Line(8)));

    let ctx = Context {
        config: &config,
        file_contents: "fn test_unreachable() {
            let x: u32 = foo();
            if x > 5 {
                bar();
            }
            unreachable!();
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(1)));
    assert!(lines.ignore.contains(&Lines::Line(2)));
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(5)));
    assert!(lines.ignore.contains(&Lines::Line(6)));
    assert!(lines.ignore.contains(&Lines::Line(7)));
}

#[test]
fn unreachable_include_returns() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn test_not_unreachable() -> Result<(), Box<dyn std::error::Error>> {
            let x: u32 = foo();
            if x > 5 {
                bar();
                return true;
            }
            std::fs::remove_dir(\"I don't exist and will definitely fail/so yeahhhh...\")?;
            unreachable!();
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(1)));
    assert!(!lines.ignore.contains(&Lines::Line(2)));
    assert!(!lines.ignore.contains(&Lines::Line(3)));
    assert!(!lines.ignore.contains(&Lines::Line(4)));
    assert!(!lines.ignore.contains(&Lines::Line(5)));
    assert!(!lines.ignore.contains(&Lines::Line(6)));
    assert!(!lines.ignore.contains(&Lines::Line(7)));
    assert!(lines.ignore.contains(&Lines::Line(8)));

    let ctx = Context {
        config: &config,
        file_contents: "fn excluded_from_coverage(option: bool) -> bool {
            if option {
                return true;
            }
            if !option {
                return false;
            }
            unreachable!();
        }
        ",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(1)));
    assert!(!lines.ignore.contains(&Lines::Line(2)));
    assert!(!lines.ignore.contains(&Lines::Line(3)));
    assert!(!lines.ignore.contains(&Lines::Line(4)));
    assert!(!lines.ignore.contains(&Lines::Line(5)));
    assert!(!lines.ignore.contains(&Lines::Line(6)));
    assert!(!lines.ignore.contains(&Lines::Line(7)));
    assert!(lines.ignore.contains(&Lines::Line(8)));
}

#[test]
fn unreachable_include_loops() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn test_not_unreachable() {
            loop {
                bar();
            }
            unreachable!();
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(1)));
    assert!(!lines.ignore.contains(&Lines::Line(2)));
    assert!(!lines.ignore.contains(&Lines::Line(3)));
    assert!(!lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(5)));

    let ctx = Context {
        config: &config,
        file_contents: "fn test_not_unreachable() {
            while true {
                bar();
            }
            unreachable!();
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(1)));
    assert!(!lines.ignore.contains(&Lines::Line(2)));
    assert!(!lines.ignore.contains(&Lines::Line(3)));
    assert!(!lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(5)));

    let ctx = Context {
        config: &config,
        file_contents: "fn test_not_unreachable() -> usize {
            for i in &[1,2,3,4] {
                return *i;
            }
            unreachable!();
        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(1)));
    assert!(!lines.ignore.contains(&Lines::Line(2)));
    assert!(!lines.ignore.contains(&Lines::Line(3)));
    assert!(!lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(5)));
}

#[test]
fn single_line_callables() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "struct A;
        impl A {
        fn foo() {}
        fn bar(i: i32) {}
        }

        fn foo() {}
        fn bar(i: i32) {}

        fn blah() {
             foo();
             A::foo();
             bar(2);
             A::bar(2);
        }
        ",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(!lines.ignore.contains(&Lines::Line(11)));
    assert!(!lines.ignore.contains(&Lines::Line(12)));
    assert!(!lines.ignore.contains(&Lines::Line(13)));
    assert!(!lines.ignore.contains(&Lines::Line(14)));
}

#[test]
fn visit_generics() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "fn blah<T>(t: T)
        where
            T: Clone,
            T: Eq
        {
            println!(\"{:?}\", t.clone());
        }

        pub trait Foo<T> // 9
        where
            T: Clone
        {
            fn cloney(&self) -> Self {
                self.clone()
            }
        }

        impl<T> Foo<T> for T // 18
        where
            T: Clone
        {}
        ",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = analysis.get_line_analysis(ctx.file.to_path_buf());
    assert!(lines.ignore.contains(&Lines::Line(2)));
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(3)));

    assert!(lines.ignore.contains(&Lines::Line(10)));
    assert!(lines.ignore.contains(&Lines::Line(11)));

    assert!(lines.ignore.contains(&Lines::Line(19)));
    assert!(lines.ignore.contains(&Lines::Line(20)));
}

#[test]
fn ignore_comment() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "/// I am a doc comment
        fn foo() -> u32 {
            let x = 5;
            // I should be ignored
            // and me as well
            x * 2
        }

        fn blah()
        {

        }",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let mut analysis = SourceAnalysis::new();
    analysis.find_ignorable_lines(&ctx);
    let lines = &analysis.lines[Path::new("")];
    assert_eq!(lines.ignore.len(), 8);
    assert!(lines.ignore.contains(&Lines::Line(1)));
    assert!(lines.ignore.contains(&Lines::Line(4)));
    assert!(lines.ignore.contains(&Lines::Line(5)));
    assert!(lines.ignore.contains(&Lines::Line(7)));
    assert!(lines.ignore.contains(&Lines::Line(8)));
    assert!(lines.ignore.contains(&Lines::Line(10)));
    assert!(lines.ignore.contains(&Lines::Line(11)));
    assert!(lines.ignore.contains(&Lines::Line(12)));
}

#[test]
fn py_attr() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "use pyo3::prelude::{pyfunction, PyResult};

            #[pyfunction]
            pub fn print_something() -> PyResult<()> {
                println!(\"foo\");
                Ok(())
            }

            struct Blah;

            #[pyimpl]
            impl Blah {
                #[pyfunction]
                fn blah() -> Self {
                    Self
                }
            }
        ",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = &analysis.lines[Path::new("")];
    assert!(lines.ignore.contains(&Lines::Line(1)));
    assert!(lines.ignore.contains(&Lines::Line(3)));
    assert!(lines.ignore.contains(&Lines::Line(11)));
    assert!(lines.ignore.contains(&Lines::Line(13)));
}

#[test]
fn handle_c_strs() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: r#"fn main() {
            const some_c_string: &CStr = c"foo";
        }"#,
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
}

#[test]
fn ignore_trait_types() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "pub trait Foo { type X; }
            struct Bar;

            impl Foo for Bar {
                type X = i32;
            }
        ",
        file: Path::new(""),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    let lines = &analysis.lines[Path::new("")];
    assert!(lines.ignore.contains(&Lines::Line(5)));
}

/// Rust omits the `r#` prefix from both module filenames and parent directories.
#[test]
fn excluded_raw_modules_use_unprefixed_paths() {
    let mut config = Config::default();
    config.set_include_tests(false);
    let ctx = Context {
        config: &config,
        file_contents: "
            #[cfg(test)]
            mod r#type;
            mod r#async {
                #[cfg(test)]
                mod r#match;
            }
            #[cfg(test)]
            mod r#loop {
                mod r#move;
            }
        ",
        file: Path::new("src/lib.rs"),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let file = parse_file(ctx.file_contents).expect("parse raw module declarations");
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&file.items, &ctx);
    let ignored = ctx.ignore_mods.into_inner();
    for path in ["src/type.rs", "src/async/match.rs", "src/loop/move.rs"] {
        assert!(
            ignored.contains(Path::new(path)),
            "{path} missing from {ignored:?}"
        );
    }
}

#[test]
fn module_nesting_correct() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: "
        #[cfg(test)]
        mod tests {
            mod inner; // should be at src/tests/inner.rs

            mod foo {
                mod innermost;
            }
        }
        ",
        file: Path::new("src/lib.rs"),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    println!("{:?}", ctx.ignore_mods.borrow());
    assert!(
        ctx.ignore_mods
            .borrow()
            .contains(&PathBuf::from("src/tests/inner.rs"))
    );

    assert!(
        ctx.ignore_mods
            .borrow()
            .contains(&PathBuf::from("src/tests/foo/innermost.rs"))
    );

    let ctx = Context {
        config: &config,
        file_contents: "
        mod bar {
            #[cfg(test)]
            mod inner; // should be at src/tests/inner.rs
        }
        ",
        file: Path::new("src/foo.rs"),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    println!("{:?}", ctx.ignore_mods);
    assert!(
        ctx.ignore_mods
            .borrow()
            .contains(&PathBuf::from("src/foo/bar/inner.rs"))
    );

    // Top-level `#[cfg(test)] mod foo;` in lib.rs must resolve to src/foo.rs,
    // not src/lib/foo.rs. Same for mod.rs and main.rs — all three file stems
    // are transparent in the module tree.
    let ctx = Context {
        config: &config,
        file_contents: "
        #[cfg(test)]
        mod tests;
        ",
        file: Path::new("src/lib.rs"),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    assert!(
        ctx.ignore_mods
            .borrow()
            .contains(&PathBuf::from("src/tests.rs"))
    );

    let ctx = Context {
        config: &config,
        file_contents: "
        #[cfg(test)]
        mod tests;
        ",
        file: Path::new("src/sub/mod.rs"),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    assert!(
        ctx.ignore_mods
            .borrow()
            .contains(&PathBuf::from("src/sub/tests.rs"))
    );

    let ctx = Context {
        config: &config,
        file_contents: "
        #[cfg(test)]
        mod tests;
        ",
        file: Path::new("src/main.rs"),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };
    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    assert!(
        ctx.ignore_mods
            .borrow()
            .contains(&PathBuf::from("src/tests.rs"))
    );
}

fn feature_gated_module_root() -> PathBuf {
    PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("tests should know the crate manifest dir"),
    )
    .join("tests/data/feature_gated_module")
}

fn feature_config(features: Option<&str>, no_default_features: bool, all_features: bool) -> Config {
    let mut config = Config::default();
    config.set_manifest(feature_gated_module_root().join("Cargo.toml"));
    config.features = features.map(str::to_string);
    config.no_default_features = no_default_features;
    config.all_features = all_features;
    config
}

fn ignored_modules_for_feature_cfg(config: &Config) -> HashSet<PathBuf> {
    let file = feature_gated_module_root().join("src/lib.rs");
    let file_contents = r#"
        #[cfg(feature = "default_child")]
        mod default_child;

        #[cfg(feature = "feature_b")]
        mod feature_b;

        #[cfg(feature = "feature_c")]
        mod feature_c;

        #[cfg(any(feature = "missing", feature = "feature_c"))]
        mod any_with_transitive_feature;

        #[cfg(all(feature = "feature_c", target_os = "definitely-not-a-target"))]
        mod all_with_unknown_target;

        #[cfg(not(feature = "feature_b"))]
        mod not_feature_b;
    "#;
    let ctx = Context {
        config,
        file_contents,
        file: &file,
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).expect("feature cfg test source should parse");
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);
    ctx.ignore_mods.into_inner()
}

/// Verifies source analysis skips modules gated by inactive explicit features.
#[test]
fn cfg_feature_modules_ignore_inactive_features() {
    let config = feature_config(None, false, false);
    let ignored_modules = ignored_modules_for_feature_cfg(&config);
    let root = feature_gated_module_root();

    assert!(ignored_modules.contains(&root.join("src/feature_b.rs")));
    assert!(ignored_modules.contains(&root.join("src/feature_c.rs")));
    assert!(ignored_modules.contains(&root.join("src/any_with_transitive_feature.rs")));
    assert!(!ignored_modules.contains(&root.join("src/default_child.rs")));
    assert!(!ignored_modules.contains(&root.join("src/not_feature_b.rs")));
}

/// Cargo accepts spaces and commas in the same `--features` list.
#[test]
fn cfg_feature_modules_accept_space_and_comma_separators() {
    let root = feature_gated_module_root();
    for features in [
        "feature_b feature_c",
        "feature_b,feature_c",
        "feature_b, feature_c,",
        "feature_b,feature_gated_module/feature_c",
    ] {
        let config = feature_config(Some(features), true, false);
        let ignored = ignored_modules_for_feature_cfg(&config);
        for module in ["src/feature_b.rs", "src/feature_c.rs"] {
            assert!(
                !ignored.contains(&root.join(module)),
                "{module} ignored with --features {features:?}"
            );
        }
    }
}

/// Verifies `--features feature_a` activates modules gated only by feature_b or feature_c.
#[test]
fn cfg_feature_modules_expand_transitive_feature_dependencies() {
    let config = feature_config(Some("feature_a"), true, false);
    let ignored_modules = ignored_modules_for_feature_cfg(&config);
    let root = feature_gated_module_root();

    assert!(!ignored_modules.contains(&root.join("src/feature_b.rs")));
    assert!(!ignored_modules.contains(&root.join("src/feature_c.rs")));
    assert!(!ignored_modules.contains(&root.join("src/any_with_transitive_feature.rs")));
    assert!(ignored_modules.contains(&root.join("src/default_child.rs")));
    assert!(ignored_modules.contains(&root.join("src/not_feature_b.rs")));
}

/// Verifies default features are expanded unless `--no-default-features` is set.
#[test]
fn cfg_feature_modules_expand_default_feature_dependencies() {
    let with_defaults = feature_config(None, false, false);
    let without_defaults = feature_config(None, true, false);
    let root = feature_gated_module_root();

    assert!(
        !ignored_modules_for_feature_cfg(&with_defaults)
            .contains(&root.join("src/default_child.rs"))
    );
    assert!(
        ignored_modules_for_feature_cfg(&without_defaults)
            .contains(&root.join("src/default_child.rs"))
    );
}

/// Verifies `--all-features` activates every feature declared by the package metadata.
#[test]
fn cfg_feature_modules_include_all_manifest_features() {
    let config = feature_config(None, true, true);
    let ignored_modules = ignored_modules_for_feature_cfg(&config);
    let root = feature_gated_module_root();

    assert!(!ignored_modules.contains(&root.join("src/default_child.rs")));
    assert!(!ignored_modules.contains(&root.join("src/feature_b.rs")));
    assert!(!ignored_modules.contains(&root.join("src/feature_c.rs")));
    assert!(ignored_modules.contains(&root.join("src/not_feature_b.rs")));
}

/// Verifies unknown cfg predicates only skip modules when a known predicate proves false.
#[test]
fn cfg_feature_modules_keep_unknown_predicates_unless_definitely_false() {
    let config = feature_config(Some("feature_a"), true, false);
    let ignored_modules = ignored_modules_for_feature_cfg(&config);
    let root = feature_gated_module_root();

    assert!(!ignored_modules.contains(&root.join("src/all_with_unknown_target.rs")));

    let config = feature_config(None, true, false);
    let ignored_modules = ignored_modules_for_feature_cfg(&config);
    assert!(ignored_modules.contains(&root.join("src/all_with_unknown_target.rs")));
}

/// Impl names must keep distinct Rust tokens separate, even when removing
/// source whitespace would turn a trait object into an existing type name.
#[test]
fn impl_names_preserve_type_separators() {
    let lines = analyse_source(
        "trait Foo { fn f(&self); }
        impl<'a> Foo for &'a str { fn f(&self) {} }
        trait Bar { fn h(&self); }
        impl<T> Bar for &mut T { fn h(&self) {} }
        trait T {}
        struct dynT;
        impl dyn T { fn g(&self) {} }
        impl dynT { fn g(&self) {} }
        impl dyn crate::T
            + Send { fn other(&self) {} }
        struct Wrapper<T: ?Sized>(T);
        impl<'a> Wrapper < [&'a /* borrowed */ mut str] > { fn nested(&self) {} }",
    );
    let names = lines
        .functions
        .keys()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    assert_eq!(
        names,
        HashSet::from([
            "<impl Foo for &'a str>::f",
            "<impl Bar for &mut T>::h",
            "dyn T::g",
            "dynT::g",
            "dyn crate::T + Send::other",
            "Wrapper<[&'a mut str]>::nested",
        ])
    );
}

#[test]
fn get_function_names() {
    let config = Config::default();
    let ctx = Context {
        config: &config,
        file_contents: r#"use std::fmt;

            pub fn add(left: usize, right: usize) -> usize { // 3
                left + right
            }

            struct Wrapper<T>(T);

            pub trait Foo {
                fn five() -> u32 { // 10
                    5
                }
                fn four() -> u32;
            }

            struct Marker;

            impl Foo for Marker {
                fn four() -> u32 { //19
                    3
                }
            }

            impl<T> fmt::Display for Wrapper<T> {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { // 25
                    writeln!(f, "Wrapped")
                }
            }

            impl<T> Wrapper<T> {
                fn unwrap(self) -> T { //31
                    self.0
                }
            }

            impl Marker {
                fn marked() -> bool { //37
                    true
                }
            }

            fn nonsense() { //42
                fn inner() { //43
                    println!("yay?");
                }
                let x = |y| println!("{}", y); //46
                println!("yabadabadoo");
                inner();
                x(6);
            }


            mod beep {
                use super::*;


                fn it_works() { //57
                    let result = add(2, 2);
                    assert_eq!(result, 4);
                }
            }

            trait Foo2 {
                fn five() -> u32;
            }

            impl Foo2 for Marker {
                fn five() -> u32 { // 68
                    10
                }
            }
        "#,
        file: Path::new("src.rs"),
        ignore_mods: RefCell::new(HashSet::new()),
        symbol_stack: RefCell::new(Vec::new()),
    };

    let parser = parse_file(ctx.file_contents).unwrap();
    let mut analysis = SourceAnalysis::new();
    analysis.process_items(&parser.items, &ctx);

    let function_map = analysis.create_function_map();

    let functions = &function_map[Path::new("src.rs")];

    let expected_fns = vec![
        Function {
            name: "add".to_string(),
            start: 3,
            end: 5,
        },
        Function {
            name: "Foo::five".to_string(),
            start: 10,
            end: 12,
        },
        Function {
            name: "<impl Foo for Marker>::four".to_string(),
            start: 19,
            end: 21,
        },
        Function {
            name: "<impl Display for Wrapper<T>>::fmt".to_string(),
            start: 25,
            end: 27,
        },
        Function {
            name: "Wrapper<T>::unwrap".to_string(),
            start: 31,
            end: 33,
        },
        Function {
            name: "Marker::marked".to_string(),
            start: 37,
            end: 39,
        },
        Function {
            name: "nonsense".to_string(),
            start: 42,
            end: 50,
        },
        Function {
            name: "nonsense::inner".to_string(),
            start: 43,
            end: 45,
        },
        Function {
            name: "beep::it_works".to_string(),
            start: 57,
            end: 60,
        },
        Function {
            name: "<impl Foo2 for Marker>::five".to_string(),
            start: 68,
            end: 70,
        },
    ];

    assert_eq!(functions, &expected_fns);
}

/// Wrapping literal arguments must keep the call itself coverable, while
/// the literal lines still need no separate coverage.
#[test]
fn multiline_calls_keep_the_callee() {
    let lines = analyse_source(
        "fn f() {
        work(
            1,
            2,
        );
        work(
            value(),
            2,
        );
    }",
    );
    assert!(!lines.should_ignore(2));
    assert!(lines.should_ignore(3));
    assert!(lines.should_ignore(4));
    assert!(!lines.should_ignore(6));
    assert!(!lines.should_ignore(7));
    assert!(lines.should_ignore(8));
}

/// A disabled `if` must not hide the reachable statement that follows it,
/// even when both branches of the disabled expression diverge.
#[test]
fn excluded_if_respects_cfg() {
    for body in ["work()", "unreachable!()"] {
        let lines = analyse_source(&format!(
            "fn f() {{
            #[cfg(not(tarpaulin_include))]
            if condition() {{
                {body}
            }} else {{
                {body}
            }}
            work();
        }}"
        ));
        for line in 2..=7 {
            assert!(lines.should_ignore(line), "line {line}");
        }
        assert!(!lines.should_ignore(8));
    }
}

/// An uninstrumented loop header can share a line with an instrumented
/// binding or call. Only the standalone header should be ignored.
#[test]
fn loop_headers_with_other_code_keep_coverage() {
    let lines = analyse_source(
        "fn f<T>(input: Option<T>) {
        match input {
            Some(x) => loop {
                work(&x);
            },
            None => {}
        }
        let value = loop {
            break 42;
        };
        work(value); loop {
            break;
        }
        loop {
            break;
        }
    }",
    );
    for line in [3, 8, 11] {
        assert!(lines.is_force_covered(line), "line {line}");
    }
    assert!(lines.should_ignore(14));
}

/// Wrapping a match in a constructor or method argument must keep its
/// successful arm coverable and exclude the unreachable fallback.
#[test]
fn match_arms_in_call_arguments() {
    for callee in ["Ok", "out.push"] {
        let lines = analyse_source(&format!(
            "fn f(x: u32) {{
            {callee}(match x {{
                0 => work(),
                _ => unreachable!(),
            }});
            {callee}(match x {{ 0 => work(), _ => unreachable!() }});
        }}"
        ));
        assert!(!lines.should_ignore(2));
        assert!(!lines.should_ignore(3));
        assert!(lines.should_ignore(4));
        assert!(!lines.should_ignore(6));
    }
}

/// Nested fields, continued expressions and struct updates can all call
/// functions. Plain values still need no separate coverage.
#[test]
fn struct_literals_keep_computed_values() {
    let lines = analyse_source(
        "fn f() -> Outer {
        Outer {
            inner: Inner {
                x: foo(),
                y: 1,
            },
            sum: foo()
                + bar(),
            ..Default::default()
        }
    }",
    );
    for line in [4, 7, 8, 9] {
        assert!(!lines.should_ignore(line), "line {line}");
    }
    assert!(lines.should_ignore(5));
}

/// A multiline signature can end on the first statement's line. Wrapping
/// the arguments or adding a where clause must not hide the body.
#[test]
fn function_body_on_final_signature_line() {
    let lines = analyse_source(
        "fn add(
        a: u32,
    ) -> u32 { a + 1 }
    fn make<T>() -> T
    where T: Default { T::default() }
    fn normal(
        a: u32,
    ) -> u32 {
        a + 1
    }",
    );
    for line in [3, 5, 9] {
        assert!(!lines.should_ignore(line), "line {line}");
    }
    assert!(lines.is_force_covered(5));
    for line in [2, 7, 8] {
        assert!(lines.should_ignore(line), "line {line}");
    }
}

/// First-line filtering must preserve function entry points regardless of
/// indentation, modifiers or an enclosing impl, while skipping a header.
#[test]
fn first_line_with_function_code() {
    let dir = tempfile::tempdir().expect("create test source directory");
    let path = dir.path().join("lib.rs");
    for (source, ignored) in [
        ("async fn f() { work() }", false),
        ("const fn f() -> u8 { 1 }", false),
        ("unsafe fn f() { work() }", false),
        ("impl S { fn f(&self) { work() } }", false),
        ("    pub fn f() { work() }", false),
        ("// header\nfn f() { work() }", true),
    ] {
        std::fs::write(&path, source).expect("write source");
        let mut analysis = SourceAnalysis::new();
        analysis.analyse_package(&path, dir.path(), &Config::default(), &mut HashSet::new());
        assert_eq!(analysis.lines[&path].should_ignore(1), ignored, "{source}");
    }
}

/// Both binary and library roots resolve nested modules relative to
/// their directory. An ordinary module introduces its own directory.
#[test]
fn nested_modules_under_binary_root() {
    let config = Config::default();
    let file_contents = "#[cfg(test)] mod tests { mod helper; }";
    let file = parse_file(file_contents).expect("parse module declarations");
    for (root, expected) in [
        ("src/main.rs", "src/tests/helper.rs"),
        ("src/lib.rs", "src/tests/helper.rs"),
        ("src/other.rs", "src/other/tests/helper.rs"),
    ] {
        let ctx = Context {
            config: &config,
            file_contents,
            file: Path::new(root),
            ignore_mods: RefCell::default(),
            symbol_stack: RefCell::default(),
        };
        SourceAnalysis::new().process_items(&file.items, &ctx);
        assert!(
            ctx.ignore_mods.borrow().contains(Path::new(expected)),
            "{root}"
        );
    }
}

/// A module can have both a source file and a directory of children.
/// Excluding the module must skip both, without swallowing its siblings.
#[test]
fn excluded_module_with_child_directory() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/excluded_module/src");
    for include in [false, true] {
        let mut config = Config::default();
        config.set_include_tests(include);
        let mut filtered = HashSet::new();
        SourceAnalysis::new().analyse_package(&root.join("lib.rs"), &root, &config, &mut filtered);
        assert_eq!(filtered.contains(&root.join("tests.rs")), !include);
        assert_eq!(filtered.contains(&root.join("tests/helper.rs")), !include);
        assert!(!filtered.contains(&root.join("lib.rs")));
    }
}

/// A crate-level exclusion on the library only applies to its modules,
/// even when other crate roots share the source directory.
#[test]
fn excluded_library_keeps_binary_roots() {
    let manifest =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/excluded_library/Cargo.toml");
    let config = Config::with_manifest(manifest);
    let analysis = SourceAnalysis::get_analysis(&config);
    // The source walker uses Cargo's root without the Windows verbatim prefix.
    let src = config.root().join("src");
    for binary in ["main.rs", "bin/tool.rs"] {
        assert!(
            !analysis.lines[&src.join(binary)].should_ignore(1),
            "{binary}"
        );
    }
    assert!(analysis.lines[&src.join("lib.rs")].should_ignore(2));
    assert!(analysis.lines[&src.join("internal.rs")].should_ignore(1));
}

/// A strong dependency reference enables the optional dependency. Neither
/// form imports the dependency's feature into the current package.
#[test]
fn dependency_features_stay_scoped() {
    let manifest =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/dependency_features/Cargo.toml");
    let mut config = Config::with_manifest(manifest);
    let lib = config.root().join("src/lib.rs");
    for feature in ["strong", "weak", "outer/std", "other/std"] {
        config.features = Some(feature.into());
        let analysis = SourceAnalysis::get_analysis(&config);
        let lines = &analysis.lines[&lib];
        assert_eq!(lines.should_ignore(3), feature != "outer/std", "{feature}");
        assert_eq!(
            lines.should_ignore(7),
            !matches!(feature, "strong" | "other/std"),
            "{feature}"
        );
    }
}

/// Function gates use the package's resolved local features. Unknown
/// target predicates alone cannot rule a function out.
#[test]
fn cfg_feature_functions_follow_enabled_features() {
    let path = feature_gated_module_root().join("src/lib.rs");
    let file_contents = r#"#[cfg(feature = "feature_c")]
        fn gated() { work() }
        #[cfg(not(feature = "feature_c"))]
        fn inverse() { work() }
        #[cfg(any(feature = "feature_c", unix))]
        fn uncertain() { work() }"#;
    let file = parse_file(file_contents).expect("parse gated functions");
    for features in [None, Some("feature_a")] {
        let config = feature_config(features, true, false);
        let ctx = Context {
            config: &config,
            file_contents,
            file: &path,
            ignore_mods: RefCell::default(),
            symbol_stack: RefCell::default(),
        };
        let mut analysis = SourceAnalysis::new();
        analysis.process_items(&file.items, &ctx);
        let lines = &analysis.lines[&path];
        assert_eq!(lines.should_ignore(2), features.is_none());
        assert_eq!(lines.should_ignore(4), features.is_some());
        assert!(!lines.should_ignore(6));
    }
}

/// The documented conditional test exclusion only applies with the
/// tarpaulin cfg enabled. Running ignored tests includes the body again.
#[test]
fn conditional_test_ignore() {
    let source = "#[test]
        #[cfg_attr(tarpaulin, ignore)]
        fn conditional() {
            work()
        }
        #[test]
        #[ignore]
        fn unconditional() {
            work()
        }";
    for avoid in [false, true] {
        for run_ignored in [false, true] {
            let mut config = Config::default();
            config.set_include_tests(true);
            config.avoid_cfg_tarpaulin = avoid;
            config.run_ignored = run_ignored;
            let lines = analyse_source_with_config(source, &config);
            assert_eq!(lines.should_ignore(4), !avoid && !run_ignored);
            assert_eq!(lines.should_ignore(9), !run_ignored);
        }
    }
}

/// Library callers can supply just a span or a token stream. Explicit
/// line exclusions must still win when there is no source text.
#[test]
fn force_cover_without_source_text() {
    let source = "fn f() {\n    first();\n    second();\n}";
    let function: ItemFn = parse_str(source).expect("parse function");
    for contents in [None, Some(source)] {
        let mut span = LineAnalysis::default();
        let mut tokens = LineAnalysis::default();
        span.add_to_ignore([2]);
        tokens.add_to_ignore([2]);
        span.cover_span(function.block.span(), contents);
        tokens.cover_token_stream(function.block.to_token_stream(), contents);
        for lines in [span, tokens] {
            assert!(!lines.is_force_covered(2));
            assert!(lines.is_force_covered(3));
        }
    }
}

/// Comments have no tokens of their own. Neither a trailing comment nor
/// a comment marker inside a string should hide executable tokens.
#[test]
fn force_cover_code_with_comment_markers() {
    let lines = analyse_source(
        r#"fn f<T>() {
        work(); // note
        let url = "https://example.com";
        work(); /* note */
        let glob = "dir/*";
        work(); /* start
           /* nested */
           end */ work();
        // standalone
        /* standalone */
    }"#,
    );
    for line in [2, 3, 4, 5, 6, 8] {
        assert!(lines.is_force_covered(line), "line {line}");
    }
    for line in [7, 9, 10] {
        assert!(!lines.is_force_covered(line), "line {line}");
    }
}
