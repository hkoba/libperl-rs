//! GH-31 item 2/3: every CV perl holds is reachable — the main
//! program, phase blocks, named subs and the anonymous subs nested in
//! any of them — and COP / CV file names can be read without
//! allocating.
//!
//! Single `#[test]`: one interpreter per process (see
//! `introspection.rs`).

use libperl_rs::*;

const SCRIPT: &str = "\
package Foo;
sub named { my $f = sub { my $g = sub { 3 }; $g->() }; $f->() }
BEGIN { $Foo::begun = 1 }
INIT { $Foo::init = 1 }
END { $Foo::ended = 1 }
package main;
my $top = sub { 42 };
print $top->();
";

/// Statements (`nextstate`) under `op`, in tree order.
fn count_statements(op: Op) -> usize {
    let own = matches!(op.opcode(), Some(opcode::OP_NEXTSTATE)) as usize;
    own + op.kids().map(count_statements).sum::<usize>()
}

#[test]
fn every_cv_is_reachable() {
    let mut perl = Perl::new();
    perl.save_begin_blocks(true);
    let empty: &[&str] = &[];
    let rc = perl.parse(&["", "-e", SCRIPT], empty);
    assert_eq!(rc, 0, "perl_parse failed");

    // ─── main program ───────────────────────────────────────────────
    let main_cv = perl.main_cv().expect("main cv");
    let main_root = perl.main_root().expect("main root after parse");
    assert!(perl.main_start().is_some());
    assert!(main_cv.root().is_null(), "main CV keeps no CvROOT of its own");
    assert!(main_cv.outside().is_none());
    assert_eq!(count_statements(main_root), 2, "`my $top = ...; print ...;`");

    // ─── phase blocks ───────────────────────────────────────────────
    let in_e = |cv: &Cv| {
        cv.first_cop(&perl)
            .and_then(|cop| cop.file_cstr().map(|f| f.to_bytes() == b"-e"))
            .unwrap_or(false)
    };
    // Count only the script's own blocks, told apart by the package
    // they were compiled in: a perl built with `usesitecustomize`
    // prepends a BEGIN block of its own to the `-e` program.
    let in_foo = |cv: &Cv| {
        cv.first_cop(&perl)
            .and_then(|cop| cop.stash_name_cstr(&perl).map(|n| n.to_bytes() == b"Foo"))
            .unwrap_or(false)
    };
    let blocks = |phase| perl.special_blocks(phase).iter().filter(|cv| in_foo(cv)).count();
    assert_eq!(blocks(Phase::Begin), 1, "kept by save_begin_blocks");
    assert_eq!(blocks(Phase::Init), 1);
    assert_eq!(blocks(Phase::End), 1);
    assert!(perl.special_blocks(Phase::Check).is_empty());

    // ─── pads: anonymous subs hang off their outer CV ───────────────
    let top_level = main_cv.inner_cvs();
    assert_eq!(top_level.len(), 1, "the file-level anonymous sub lives in the main pad");
    assert!(top_level[0].is_anon());
    assert_eq!(top_level[0].outside().map(|c| c.as_ptr()), Some(main_cv.as_ptr()));
    assert_eq!(top_level[0].depth(), 0, "not running");

    // ─── the combined walk ──────────────────────────────────────────
    let mut found: Vec<(Cv, CvOrigin)> = Vec::new();
    let mut walker = CvWalker::new(&perl);
    walker.walk(&mut |cv, origin| found.push((cv, origin)));

    let count = |o: CvOrigin| {
        found
            .iter()
            .filter(|(cv, origin)| *origin == o && (o == CvOrigin::Main || in_foo(cv)))
            .count()
    };
    assert_eq!(count(CvOrigin::Main), 1);
    assert_eq!(count(CvOrigin::Phase(Phase::Begin)), 1);
    assert_eq!(count(CvOrigin::Phase(Phase::Init)), 1);
    assert_eq!(count(CvOrigin::Phase(Phase::End)), 1);

    // Everything written in the script, wherever it hangs: the three
    // anonymous subs (`$top`, `$f`, and `$g` nested two levels down)
    // are what a StashWalker alone never sees.
    let in_script: Vec<&(Cv, CvOrigin)> = found
        .iter()
        .filter(|(cv, origin)| *origin != CvOrigin::Main && in_e(cv))
        .collect();
    let anon = in_script.iter().filter(|(cv, _)| cv.is_anon()).count();
    assert_eq!(anon, 3, "all nested anonymous subs found");
    assert!(
        in_script
            .iter()
            .any(|(cv, origin)| *origin == CvOrigin::Named
                && cv.names(&perl).map(|n| n.0).as_deref() == Some("Foo::named")),
        "named sub keeps its Named origin"
    );

    // A second walk reports nothing new.
    let mut again = 0;
    walker.walk(&mut |_, _| again += 1);
    assert_eq!(again, 0);

    // ─── borrowed names ─────────────────────────────────────────────
    let named = found
        .iter()
        .find(|(cv, _)| cv.names(&perl).map(|n| n.0).as_deref() == Some("Foo::named"))
        .unwrap()
        .0;
    let cop = named.first_cop(&perl).unwrap();
    assert_eq!(cop.file_cstr().unwrap().to_bytes(), b"-e");
    assert_eq!(cop.file().as_deref(), Some("-e"));
    assert!(!cop.file_ptr().is_null());
    assert_eq!(cop.stash_name_cstr(&perl).unwrap().to_bytes(), b"Foo");
    assert_eq!(named.file_cstr().unwrap().to_bytes(), b"-e");

    // Statements of one compilation unit name the same file; where
    // perl shares the buffer (non-threaded, or threaded 5.38+) a hook
    // can tell by comparing pointers alone.
    let cops: Vec<Cop> = {
        fn collect(perl: &Perl, op: Op, out: &mut Vec<Cop>) {
            if let Some(cop) = op.as_cop(perl) {
                out.push(cop);
            }
            for kid in op.kids() {
                collect(perl, kid, out);
            }
        }
        let mut v = Vec::new();
        collect(&perl, main_root, &mut v);
        v
    };
    assert!(cops.len() >= 2);
    assert_eq!(cops[0].file_cstr(), cops[1].file_cstr());
    #[cfg(any(not(perl_useithreads), perlapi_ver38))]
    assert_eq!(cops[0].file_ptr(), cops[1].file_ptr());

    // ─── walk_cvs agrees with walk ──────────────────────────────────
    let mut n_entries = 0;
    StashWalker::new(&perl).walk("main", &mut |_| n_entries += 1);
    let mut n_cvs = 0;
    StashWalker::new(&perl).walk_cvs("main", &mut |_| n_cvs += 1);
    assert_eq!(n_entries, n_cvs);
}
