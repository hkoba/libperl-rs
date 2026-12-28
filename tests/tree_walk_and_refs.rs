//! GH-37: what a coverage tool built on GH-31 / GH-33 still had to do
//! with raw pointers — reading `op_targ` / `op_private` / `op_other`,
//! reaching the replacement code of `s///e`, knowing where a nested
//! CV sits, and keeping a CV alive.
//! GH-44: starting points of the caller's own for the CV walk.
//!
//! Single `#[test]`: one interpreter per process (see
//! `introspection.rs`).

use libperl_rs::*;

// One construct per line: the tests tell subs apart by line number.
const SCRIPT: &str = "\
package Foo;
sub named {
  my $f = sub {
    my $g = sub { 3 };
    $g->() };
  my $h = sub { 4 };
  $f->() + $h->() }
sub subst { my $s = shift; $s =~ s/(\\d+)/my $n = $1; $n * 2/e; $s }
sub plain { my $s = shift; $s =~ s/(\\d+)/N/; $s }
sub interp { my $s = shift; $s =~ s/(\\d+)/<$1>/; $s }
sub logic { my $x = shift; local $Foo::g = 1; $x && do { $Foo::g = 2 }; $x }
INIT { $Foo::init = 1 }
END { $Foo::ended = 1 }
package main;
*Foo::alias = sub { 7 };
my $count = 0;
*Foo::closure = sub {
  $count++;
  my $in = sub { $count + 1 };
  $in->() };
print Foo::named(), Foo::subst('a21'), Foo::plain('b3'), Foo::interp('c4'), Foo::logic(1), Foo::alias(), Foo::closure(), qq{\\n};
";

fn is_statement(op: &Op) -> bool {
    matches!(op.opcode(), Some(opcode::OP_NEXTSTATE | opcode::OP_DBSTATE))
}

/// The hand-written recursion `Op::walk` replaces.
fn by_kids(op: Op, out: &mut Vec<Op>) {
    out.push(op);
    for kid in op.kids() {
        by_kids(kid, out);
    }
}

fn ptrs(ops: &[Op]) -> Vec<*mut libperl_sys::OP> {
    ops.iter().map(|op| op.as_ptr()).collect()
}

/// The sub `Foo::<name>`.
fn sub(perl: &Perl, name: &str) -> Cv {
    let mut found = None;
    StashWalker::new(perl).walk("Foo", &mut |e| {
        if e.name == name {
            found = Some(e.cv);
        }
    });
    found.unwrap_or_else(|| panic!("no sub Foo::{name}"))
}

/// Line of the CV's first statement.
fn line(perl: &Perl, cv: &Cv) -> Option<u32> {
    cv.first_cop(perl).map(|cop| cop.line())
}

/// Whether the CV's first statement was compiled in package Foo.
/// Tells the script's own phase blocks from the BEGIN block a perl
/// built with `usesitecustomize` prepends.
fn in_foo(perl: &Perl, cv: &Cv) -> bool {
    cv.first_cop(perl)
        .and_then(|cop| cop.stash_name_cstr(perl).map(|n| n.to_bytes() == b"Foo"))
        .unwrap_or(false)
}

#[test]
fn tree_walk_and_refs() {
    let mut perl = Perl::new();
    let empty: &[&str] = &[];
    let rc = perl.parse(&["", "-e", SCRIPT], empty);
    assert_eq!(rc, 0, "perl_parse failed");

    // ─── Op::walk: same as recursing over kids() ... ────────────────
    for name in ["named", "plain", "logic"] {
        let root = sub(&perl, name).root_op().unwrap();
        let mut manual = Vec::new();
        by_kids(root, &mut manual);
        let walked: Vec<Op> = root.walk().collect();
        assert_eq!(ptrs(&walked), ptrs(&manual), "Foo::{name}: preorder, root first");
        assert!(
            walked.iter().all(|op| op.pm_replroot().is_none()),
            "Foo::{name}: nothing to compute in a replacement"
        );
    }

    // ─── ... except that it reaches the code of s///e ───────────────
    let root = sub(&perl, "subst").root_op().unwrap();
    let mut manual = Vec::new();
    by_kids(root, &mut manual);
    let walked: Vec<Op> = root.walk().collect();
    let statements = |ops: &[Op]| ops.iter().filter(|op| is_statement(op)).count();
    assert_eq!(statements(&manual), 3, "`my $s = shift; $s =~ ...; $s`");
    assert_eq!(
        statements(&walked),
        5,
        "plus `my $n = $1; $n * 2` inside the replacement"
    );
    let subst_ops: Vec<&Op> = walked
        .iter()
        .filter(|op| op.opcode() == Some(opcode::OP_SUBST))
        .collect();
    assert_eq!(subst_ops.len(), 1);
    let repl = subst_ops[0].pm_replroot().expect("s///e keeps its code in op_pmreplroot");
    assert!(
        !ptrs(&manual).contains(&repl.as_ptr()),
        "the replacement code is not under op_first"
    );
    // An interpolated replacement is kept there too; it just holds
    // no statements.
    let interp: Vec<Op> = sub(&perl, "interp").root_op().unwrap().walk().collect();
    assert!(interp.iter().any(|op| op.pm_replroot().is_some()));
    assert_eq!(statements(&interp), 3);
    // Statements still come out in source order.
    let lines: Vec<u32> = walked
        .iter()
        .filter_map(|op| op.as_cop(&perl))
        .map(|cop| cop.line())
        .collect();
    assert!(lines.windows(2).all(|w| w[0] <= w[1]), "{lines:?}");

    // ─── op_targ / op_private / op_other ────────────────────────────
    let logic: Vec<Op> = sub(&perl, "logic").root_op().unwrap().walk().collect();
    // `$Foo::g` compiles to rv2sv(gv), which the optimiser turns into
    // a nulled rv2sv over a gvsv.
    assert!(
        logic
            .iter()
            .any(|op| op.nulled_opcode() == Some(opcode::OP_RV2SV)),
        "ex-rv2sv found through nulled_opcode"
    );
    for op in &logic {
        if op.opcode() != Some(opcode::OP_NULL) {
            assert_eq!(op.nulled_opcode(), None, "live ops were never nulled");
        } else if op.targ() == 0 {
            assert_eq!(op.nulled_opcode(), None, "a null op that never was anything");
        }
    }
    assert!(
        logic
            .iter()
            .any(|op| op.opcode() != Some(opcode::OP_NULL) && op.targ() > 0),
        "`my $x` gives some op a pad offset in op_targ"
    );
    assert!(
        logic.iter().any(|op| op.opcode() == Some(opcode::OP_GVSV)
            && (op.private() as u32 & libperl_sys::OPpLVAL_INTRO) != 0),
        "`local $Foo::g` sets OPpLVAL_INTRO on the gvsv"
    );
    #[cfg(perlapi_ver26)]
    {
        let ands: Vec<&Op> = logic
            .iter()
            .filter(|op| op.opcode() == Some(opcode::OP_AND))
            .collect();
        assert_eq!(ands.len(), 1, "one `&&` in the sub");
        let other = ands[0].other(&perl).expect("an `and` has op_other");
        assert!(
            ptrs(&logic).contains(&other.as_ptr()),
            "op_other points into the same tree"
        );
        assert_ne!(Some(other.as_ptr()), ands[0].next().map(|op| op.as_ptr()));
        assert!(
            logic
                .iter()
                .filter(|op| op.opcode() != Some(opcode::OP_AND))
                .all(|op| op.other(&perl).is_none()),
            "only LOGOPs answer"
        );
    }

    // ─── Cv::refcnt_inc keeps phase blocks perl is about to free ────
    let inits: Vec<Cv> = perl
        .special_blocks(Phase::Init)
        .iter()
        .filter(|cv| in_foo(&perl, cv))
        .map(Cv::refcnt_inc)
        .collect();
    assert_eq!(inits.len(), 1);
    let init = inits[0];
    assert_eq!(init.refcnt(), 2, "perl's list and ours");
    let init_root = init.root_op().unwrap().as_ptr();

    assert_eq!(perl.run(), 0, "perl_run failed");

    assert!(
        perl.special_blocks(Phase::Init).is_empty(),
        "perl dropped the INIT blocks as they ran"
    );
    assert_eq!(init.refcnt(), 1, "only our reference is left");
    assert_eq!(init.root_op().map(|op| op.as_ptr()), Some(init_root), "body intact");
    assert_eq!(line(&perl, &init), Some(12));

    // ─── CvWalker::walk_tree: parent, depth and order ───────────────
    let mut nodes: Vec<CvNode> = Vec::new();
    let mut walker = CvWalker::new(&perl);
    walker.walk_tree(&mut |node| nodes.push(*node));

    assert_eq!(nodes[0].origin, CvOrigin::Main, "main program first");
    assert_eq!((nodes[0].depth, nodes[0].parent.is_none()), (0, true));
    for node in &nodes {
        match node.origin {
            CvOrigin::Inner => {
                assert!(node.depth >= 1);
                assert!(node.parent.is_some());
            }
            _ => {
                assert_eq!(node.depth, 0);
                assert!(node.parent.is_none());
            }
        }
    }

    // `named` is followed at once by what is nested in it, in source
    // order: $f (line 3), $g inside $f (line 4), then $h (line 6).
    let named = sub(&perl, "named");
    let at = nodes
        .iter()
        .position(|n| n.cv.as_ptr() == named.as_ptr())
        .expect("Foo::named reported");
    assert_eq!(nodes[at].origin, CvOrigin::Named);
    let nested: Vec<(usize, Option<u32>, Option<*mut libperl_sys::CV>)> = nodes[at + 1..]
        .iter()
        .take_while(|n| n.depth > 0)
        .map(|n| (n.depth, line(&perl, &n.cv), n.parent.map(|p| p.as_ptr())))
        .collect();
    let f = nodes[at + 1].cv.as_ptr();
    assert_eq!(
        nested,
        vec![
            (1, Some(4), Some(named.as_ptr())), // $f: its first statement is `my $g = ...`
            (2, Some(4), Some(f)),              // $g
            (1, Some(6), Some(named.as_ptr())), // $h
        ]
    );
    assert!(nodes[at + 1..at + 4].iter().all(|n| n.cv.is_anon()));

    // `*Foo::alias = sub { 7 }`: the sub sits both in the stash and in
    // the main program's pad. It is reported once, under its name.
    let alias = sub(&perl, "alias");
    let as_alias: Vec<&CvNode> = nodes
        .iter()
        .filter(|n| n.cv.as_ptr() == alias.as_ptr())
        .collect();
    assert_eq!(as_alias.len(), 1);
    assert_eq!(as_alias[0].origin, CvOrigin::Named);
    assert_eq!(as_alias[0].depth, 0);
    assert!(
        perl.main_cv()
            .unwrap()
            .inner_cvs()
            .iter()
            .any(|cv| cv.as_ptr() == alias.as_ptr()),
        "...although the main pad holds it too"
    );

    // `*Foo::closure = sub { ... $count ... }` (GH-40): a closure, so
    // the stash holds a clone and the main pad the prototype — two
    // CVs on one op tree. The code is reported once, under its name,
    // and the sub nested in it comes below the name.
    let closure = sub(&perl, "closure");
    let tree = closure.root();
    assert!(
        perl.main_cv()
            .unwrap()
            .inner_cvs()
            .iter()
            .any(|cv| cv.as_ptr() != closure.as_ptr() && cv.root() == tree),
        "the main pad holds the prototype: another CV, same op tree"
    );
    let on_tree: Vec<usize> = (0..nodes.len())
        .filter(|&i| nodes[i].cv.root() == tree)
        .collect();
    assert_eq!(on_tree.len(), 1, "prototype left out");
    let at = on_tree[0];
    assert_eq!(nodes[at].cv.as_ptr(), closure.as_ptr());
    assert_eq!((nodes[at].origin, nodes[at].depth), (CvOrigin::Named, 0));
    let nested: Vec<(usize, Option<u32>, Option<*mut libperl_sys::CV>)> = nodes[at + 1..]
        .iter()
        .take_while(|n| n.depth > 0)
        .map(|n| (n.depth, line(&perl, &n.cv), n.parent.map(|p| p.as_ptr())))
        .collect();
    assert_eq!(nested, vec![(1, Some(19), Some(closure.as_ptr()))], "$in");

    // Without the other starting points to give way to, visit_tree
    // from the main program does report the prototype.
    let mut from_main: Vec<CvNode> = Vec::new();
    CvWalker::new(&perl).visit_tree(perl.main_cv().unwrap(), CvOrigin::Main, &mut |n| {
        from_main.push(*n)
    });
    assert!(
        from_main
            .iter()
            .any(|n| n.depth == 1 && n.cv.root() == tree && n.cv.as_ptr() != closure.as_ptr())
    );

    // ─── walk_tree_from (GH-44): starting points of the caller ──────
    // The defaults are what walk_tree starts from, in its order.
    let fresh = CvWalker::new(&perl);
    let defaults = fresh.default_roots();
    let depth0: Vec<(*mut libperl_sys::CV, CvOrigin)> = nodes
        .iter()
        .filter(|n| n.depth == 0)
        .map(|n| (n.cv.as_ptr(), n.origin))
        .collect();
    let reported: Vec<(*mut libperl_sys::CV, CvOrigin)> = defaults
        .iter()
        .filter(|(cv, origin)| *origin == CvOrigin::Main || !cv.root().is_null())
        .filter(|(cv, _)| !cv.is_xsub())
        .map(|(cv, origin)| (cv.as_ptr(), *origin))
        .collect();
    assert_eq!(depth0, reported);

    // Our own: the INIT block perl let go of, in front; the main
    // program — whose pad holds `alias` and the prototype of
    // `closure` — before the named subs; one root listed twice.
    let mut roots = vec![(init, CvOrigin::Phase(Phase::Init))];
    roots.extend(defaults.iter().copied());
    roots.push((closure, CvOrigin::Named));
    let mut own: Vec<CvNode> = Vec::new();
    CvWalker::new(&perl).walk_tree_from(&roots, &mut |n| own.push(*n));

    assert_eq!(own[0].cv.as_ptr(), init.as_ptr(), "order as given");
    assert_eq!((own[0].origin, own[0].depth), (CvOrigin::Phase(Phase::Init), 0));
    // The rest is what walk_tree reported: the roots still give way
    // to one another, and the duplicate is skipped.
    let key = |n: &CvNode| (n.cv.as_ptr(), n.origin, n.depth, n.parent.map(|p| p.as_ptr()));
    assert_eq!(
        own[1..].iter().map(key).collect::<Vec<_>>(),
        nodes.iter().map(key).collect::<Vec<_>>()
    );

    // Order is the caller\x27s: named subs first, main program last.
    // `alias` and `closure` still come under their names.
    let mut reversed = defaults.clone();
    reversed.reverse();
    let mut rev: Vec<CvNode> = Vec::new();
    CvWalker::new(&perl).walk_tree_from(&reversed, &mut |n| rev.push(*n));
    assert_eq!(rev.len(), nodes.len());
    assert_eq!(rev.iter().rfind(|n| n.depth == 0).unwrap().origin, CvOrigin::Main);
    let on_tree: Vec<&CvNode> = rev.iter().filter(|n| n.cv.root() == closure.root()).collect();
    assert_eq!(on_tree.len(), 1);
    assert_eq!((on_tree[0].cv.as_ptr(), on_tree[0].depth), (closure.as_ptr(), 0));

    // Only the roots given count: without the named subs, the main
    // program\x27s pad is reported as it is.
    let mut main_only: Vec<CvNode> = Vec::new();
    CvWalker::new(&perl).walk_tree_from(
        &[(perl.main_cv().unwrap(), CvOrigin::Main)],
        &mut |n| main_only.push(*n),
    );
    assert_eq!(
        main_only.iter().map(key).collect::<Vec<_>>(),
        from_main.iter().map(key).collect::<Vec<_>>()
    );

    // walk() is walk_tree() without the extras.
    let mut plain: Vec<(*mut libperl_sys::CV, CvOrigin)> = Vec::new();
    CvWalker::new(&perl).walk(&mut |cv, origin| plain.push((cv.as_ptr(), origin)));
    let tree: Vec<(*mut libperl_sys::CV, CvOrigin)> =
        nodes.iter().map(|n| (n.cv.as_ptr(), n.origin)).collect();
    assert_eq!(plain, tree);

    // visit_tree: a CV the walk had no way to find (perl let go of it).
    let mut again = 0;
    walker.walk_tree(&mut |_| again += 1);
    assert_eq!(again, 0, "a second walk reports nothing new");
    let mut visited: Vec<CvNode> = Vec::new();
    walker.visit_tree(init, CvOrigin::Phase(Phase::Init), &mut |n| visited.push(*n));
    assert_eq!(visited.len(), 1);
    assert_eq!(visited[0].cv.as_ptr(), init.as_ptr());
    assert_eq!((visited[0].depth, visited[0].parent.is_none()), (0, true));

    // Done with the INIT block: give the reference back.
    unsafe { init.refcnt_dec(&perl) };
}
