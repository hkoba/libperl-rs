//! GH-33 item 1: `RunopsHook` wraps `PL_runops`.
//!
//! Single `#[test]`: one interpreter per process.

use std::os::raw::c_int;
use std::sync::atomic::{AtomicUsize, Ordering};

use libperl_rs::*;

// `sort` with a comparator that calls a sub makes perl enter a nested
// op loop for each comparison.
const SCRIPT: &str = "\
sub cmp_num { $_[0] <=> $_[1] }
our @sorted = sort { cmp_num($a, $b) } 3, 1, 2;
our $joined = join ',', @sorted;
";

static COUNTING: AtomicUsize = AtomicUsize::new(0);
static LOOPS: AtomicUsize = AtomicUsize::new(0);
static DEPTH: AtomicUsize = AtomicUsize::new(0);
static MAX_DEPTH: AtomicUsize = AtomicUsize::new(0);
static FIRST_OP_SEEN: AtomicUsize = AtomicUsize::new(0);
static RUNOPS: RunopsHook = RunopsHook::new();
static OTHER: RunopsHook = RunopsHook::new();

#[perl_hook]
fn wrap_loop(perl: &Perl) -> c_int {
    let counting = COUNTING.load(Ordering::Relaxed) != 0;
    if counting {
        LOOPS.fetch_add(1, Ordering::Relaxed);
        let depth = DEPTH.fetch_add(1, Ordering::Relaxed) + 1;
        MAX_DEPTH.fetch_max(depth, Ordering::Relaxed);
        // PL_op is the first op the loop will run.
        if perl.current_op().is_some() {
            FIRST_OP_SEEN.fetch_add(1, Ordering::Relaxed);
        }
    }
    let rc = unsafe { RUNOPS.call_original(perl) };
    if counting {
        DEPTH.fetch_sub(1, Ordering::Relaxed);
    }
    rc
}

#[test]
fn runops_hook_wraps_every_loop() {
    let mut perl = Perl::new();

    assert!(!RUNOPS.is_installed());
    unsafe {
        assert!(RUNOPS.install(&perl, wrap_loop));
        // A slot holds one hook.
        assert!(!RUNOPS.install(&perl, wrap_loop));
    }
    assert!(RUNOPS.is_installed());

    let empty: &[&str] = &[];
    let rc = perl.parse(&["", "-e", SCRIPT], empty);
    assert_eq!(rc, 0, "perl_parse failed");

    COUNTING.store(1, Ordering::Relaxed);
    let rc = perl.run();
    COUNTING.store(0, Ordering::Relaxed);
    assert_eq!(rc, 0, "perl_run failed");

    // The original loop still ran: the program worked.
    let joined = perl.get_sv("main::joined", 0).expect("$main::joined");
    assert_eq!(joined.pv(&perl), b"1,2,3");

    // One loop for the main program, plus at least two comparisons to
    // sort three numbers, each a loop nested in the main one.
    let loops = LOOPS.load(Ordering::Relaxed);
    assert!(loops >= 3, "saw {loops} loops");
    assert_eq!(MAX_DEPTH.load(Ordering::Relaxed), 2);
    assert_eq!(DEPTH.load(Ordering::Relaxed), 0);
    assert_eq!(FIRST_OP_SEEN.load(Ordering::Relaxed), loops);

    // After uninstall the interpreter runs loops directly again, and
    // a second slot can take over from the restored state.
    unsafe {
        RUNOPS.uninstall(&perl);
        assert!(OTHER.install(&perl, wrap_loop));
        OTHER.uninstall(&perl);
    }
}
