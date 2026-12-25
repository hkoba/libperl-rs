//! GH-31 items 1/4: pp hooks, check hooks and the op-free hook,
//! written once with `#[perl_hook]` for both build modes.
//!
//! Single `#[test]`: one interpreter per process, and `PL_ppaddr` is
//! process-global.

use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use libperl_rs::*;

const SCRIPT: &str = "\
our $n = 0;
for my $i (1..10) { $n += $i }
sub f { 1 }
f(); f();
eval q{ $n += 0; 1 };
";

static COUNTING: AtomicUsize = AtomicUsize::new(0);
static STATEMENTS: AtomicUsize = AtomicUsize::new(0);
static LAST_FILE: AtomicPtr<std::os::raw::c_char> = AtomicPtr::new(std::ptr::null_mut());
static FILE_CHANGES: AtomicUsize = AtomicUsize::new(0);
static NEXTSTATE: PpHook = PpHook::new();

#[perl_hook]
fn count_statement(perl: &Perl) -> *mut OP {
    if COUNTING.load(Ordering::Relaxed) != 0 {
        STATEMENTS.fetch_add(1, Ordering::Relaxed);
        // The per-statement fast path a collector wants: PL_op is the
        // COP, and "same file as last time" is a pointer comparison.
        let op = perl.current_op().expect("PL_op inside a pp function");
        let cop = op.as_cop(perl).expect("nextstate is a COP");
        let file = cop.file_ptr() as *mut _;
        if LAST_FILE.swap(file, Ordering::Relaxed) != file {
            FILE_CHANGES.fetch_add(1, Ordering::Relaxed);
        }
    }
    unsafe { NEXTSTATE.call_original(perl) }
}

static CALLS_COMPILED: AtomicUsize = AtomicUsize::new(0);
static ENTERSUB: CheckHook = CheckHook::new();

#[perl_hook]
fn check_entersub(perl: &Perl, op: *mut OP) -> *mut OP {
    CALLS_COMPILED.fetch_add(1, Ordering::Relaxed);
    unsafe { ENTERSUB.call_original(perl, op) }
}

static FREED: AtomicUsize = AtomicUsize::new(0);
static FREED_STATEMENTS: AtomicUsize = AtomicUsize::new(0);
static OPFREE: OpFreeHook = OpFreeHook::new();

#[perl_hook]
fn on_op_free(perl: &Perl, op: *mut OP) {
    FREED.fetch_add(1, Ordering::Relaxed);
    if let Some(op) = Op::from_raw(op) {
        if op.opcode() == Some(opcode::OP_NEXTSTATE) {
            FREED_STATEMENTS.fetch_add(1, Ordering::Relaxed);
        }
    }
    unsafe { OPFREE.call_previous(perl, op) }
}

#[test]
fn hooks_fire_and_chain() {
    let mut perl = Perl::new();

    assert!(!NEXTSTATE.is_installed());
    unsafe {
        assert!(NEXTSTATE.install(&perl, opcode::OP_NEXTSTATE, count_statement));
        // A slot holds one hook.
        assert!(!NEXTSTATE.install(&perl, opcode::OP_DBSTATE, count_statement));
        ENTERSUB.install(&perl, opcode::OP_ENTERSUB, check_entersub);
        OPFREE.install(&perl, on_op_free);
    }
    assert!(NEXTSTATE.is_installed());

    let empty: &[&str] = &[];
    let rc = perl.parse(&["", "-e", SCRIPT], empty);
    assert_eq!(rc, 0, "perl_parse failed");

    // Compile time: the checker saw both `f()` calls.
    assert_eq!(CALLS_COMPILED.load(Ordering::Relaxed), 2);

    // Run time: count only the main program (a perl built with
    // `usesitecustomize` already ran statements during parse).
    let freed_before_run = FREED_STATEMENTS.load(Ordering::Relaxed);
    COUNTING.store(1, Ordering::Relaxed);
    let rc = perl.run();
    COUNTING.store(0, Ordering::Relaxed);
    assert_eq!(rc, 0, "perl_run failed");

    // `our $n = 0;` 1 + `for` 1 + loop body 10 + `f();` twice 2
    // + the body of f twice 2 + `eval q{...};` 1 + the two statements
    // inside the eval 2.
    assert_eq!(STATEMENTS.load(Ordering::Relaxed), 19);

    // The original pp_nextstate still ran: the program worked.
    let n = perl.get_sv("main::n", 0).expect("$main::n");
    assert_eq!(n.iv(&perl), 55);

    // The file pointer changed on entry to `-e` and into the eval
    // (no statement follows the eval, so: 2) — where perl shares the
    // file buffer between COPs. Threaded perls before 5.38 give each
    // COP its own copy, so there it changes at least that often.
    #[cfg(any(not(perl_useithreads), perlapi_ver38))]
    assert_eq!(FILE_CHANGES.load(Ordering::Relaxed), 2);
    #[cfg(not(any(not(perl_useithreads), perlapi_ver38)))]
    assert!(FILE_CHANGES.load(Ordering::Relaxed) >= 2);

    // The string eval's ops were freed when it returned, and the hook
    // was told about its two statements.
    assert!(FREED_STATEMENTS.load(Ordering::Relaxed) >= freed_before_run + 2);
    assert!(FREED.load(Ordering::Relaxed) > 0);

    // Uninstall: ops compiled from here on bypass the hook.
    unsafe {
        NEXTSTATE.uninstall(&perl);
        OPFREE.uninstall(&perl);
    }
}
