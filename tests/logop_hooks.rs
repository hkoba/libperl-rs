//! GH-46: what a pp hook on the logical ops needs — the operand on
//! the stack, its truth, the op's context, `op_other`, a per-op
//! `op_ppaddr` to see the right-hand side, and a call back into Perl.
//!
//! Single `#[test]`: one interpreter per process, and `PL_ppaddr` is
//! process-global.

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use libperl_rs::*;

const SCRIPT: &str = r#"
package Counted;
use overload 'bool' => sub { $main::asked++; ${$_[0]} }, fallback => 1;
package main;
our ($asked, $noted, $last_ctx) = (0, 0, '');
our @r;
sub note { $noted += $_[0] }
sub last_or { $_[0] || 0 }
sub add { $_[0] + $_[1] }
sub many { (1, 2, 3) }
sub ctx { $last_ctx = wantarray ? 'list' : defined(wantarray) ? 'scalar' : 'void' }
sub boom { die "boom\n" }
sub r_joined { join ',', @r }
our $cb = sub { join '-', @_ };
my ($t, $f) = (5, 0);
$r[0] = $t || 7;
$r[1] = $f || 7;
$r[2] = $f || 0;
$r[3] = $t && 9;
$r[4] = $f ? 1 : 2;
my $obj = bless \(my $v = 1), 'Counted';
$obj || note(100);
my $obj0 = bless \(my $w = 0), 'Counted';
our $x = ($obj xor $obj0);
our $y = ($obj xor $obj);
my @l = last_or(0);
my $s = last_or(3);
last_or(1);
"#;

/// One execution of a hooked op, or the value its right-hand side
/// left (`Right`).
#[derive(Debug, PartialEq)]
enum Seen {
    Logop {
        op: opcode,
        left: bool,
        want: Option<Want>,
        gimme: Want,
    },
    Right(IV),
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static EVENTS: Mutex<Vec<Seen>> = Mutex::new(Vec::new());
static NOT_LOGOP: AtomicUsize = AtomicUsize::new(0);
static LOST_REDIRECTS: AtomicUsize = AtomicUsize::new(0);

static OR: PpHook = PpHook::new();
static AND: PpHook = PpHook::new();
static COND: PpHook = PpHook::new();
static XOR: PpHook = PpHook::new();
static XORS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Ops redirected to `after_right`, with what they ran before.
    static REDIRECTED: RefCell<Vec<(usize, PpAddr)>> = const { RefCell::new(Vec::new()) };
}

/// Runs in place of the op that follows a right-hand side: the value
/// that side produced is on top of the stack.
#[perl_hook]
fn after_right(perl: &Perl) -> *mut OP {
    let op = perl.current_op().expect("PL_op inside a pp function");
    let key = op.as_ptr() as usize;
    let saved = REDIRECTED.with(|r| {
        let mut r = r.borrow_mut();
        r.iter().position(|&(k, _)| k == key).map(|i| r.swap_remove(i).1)
    });
    let orig = saved.unwrap_or_else(|| {
        LOST_REDIRECTS.fetch_add(1, Ordering::Relaxed);
        PpHook::current(op.opcode().expect("a core op"))
    });
    if let Some(value) = perl.stack_top() {
        EVENTS.lock().unwrap().push(Seen::Right(value.iv(perl)));
    }
    unsafe {
        op.set_ppaddr(orig);
        perl.call_pp(orig)
    }
}

fn logop_seen(perl: &Perl, slot: &PpHook, right_runs_when: Option<bool>) -> *mut OP {
    if !ACTIVE.load(Ordering::Relaxed) {
        return unsafe { slot.call_original(perl) };
    }
    let op = perl.current_op().expect("PL_op inside a pp function");
    let other = op.other(perl).map(|o| o.as_ptr());
    if !op.is_logop(perl) || other.is_none() || other != unsafe { op.other_unchecked() }.map(|o| o.as_ptr()) {
        NOT_LOGOP.fetch_add(1, Ordering::Relaxed);
    }
    let operand = perl.stack_top().expect("a logical op has an operand");
    let want = op.want();
    let gimme = perl.gimme();

    // An object with overloaded `bool` is asked once, here; the
    // original then tests the plain boolean left in its place.
    let left = operand.is_true(perl);
    if operand.has_amagic() && gimme == Want::Void {
        unsafe { perl.set_stack_top(perl.bool_sv(left)) };
    }

    EVENTS.lock().unwrap().push(Seen::Logop {
        op: op.opcode().expect("a core op"),
        left,
        want,
        gimme,
    });

    match right_runs_when {
        // The right-hand side is about to run: watch the op where
        // both paths meet again.
        Some(when) if when == left => {
            if let Some(after) = op.next() {
                if let Some(orig) = unsafe { after.set_ppaddr(after_right) } {
                    REDIRECTED.with(|r| r.borrow_mut().push((after.as_ptr() as usize, orig)));
                }
            }
        }
        Some(_) => {}
        // `?:` — call back into Perl from inside the hook.
        None => {
            let one = [Sv::new_iv(perl, 1)];
            let ret = perl.call_pv("main::note", &one, Want::Void);
            assert!(matches!(ret, Ok(ref v) if v.is_empty()));
        }
    }
    unsafe { slot.call_original(perl) }
}

#[perl_hook]
fn hook_or(perl: &Perl) -> *mut OP {
    logop_seen(perl, &OR, Some(false))
}

#[perl_hook]
fn hook_and(perl: &Perl) -> *mut OP {
    logop_seen(perl, &AND, Some(true))
}

/// `xor` has both operands on the stack. Each is asked once, left
/// first, and replaced by the plain boolean where it sits.
#[perl_hook]
fn hook_xor(perl: &Perl) -> *mut OP {
    if ACTIVE.load(Ordering::Relaxed) {
        XORS.fetch_add(1, Ordering::Relaxed);
        for depth in [1, 0] {
            let operand = perl.stack_peek(depth).expect("xor has two operands");
            let truth = operand.is_true(perl);
            unsafe { perl.set_stack_peek(depth, perl.bool_sv(truth)) };
        }
    }
    unsafe { XOR.call_original(perl) }
}

#[perl_hook]
fn hook_cond(perl: &Perl) -> *mut OP {
    logop_seen(perl, &COND, None)
}

fn iv_of(perl: &Perl, name: &str) -> IV {
    perl.get_sv(name, 0).unwrap_or_else(|| panic!("no ${name}")).iv(perl)
}

fn string_of(perl: &Perl, sv: Sv) -> String {
    String::from_utf8_lossy(sv.pv(perl)).into_owned()
}

#[test]
fn logop_hooks_see_operands_and_call_perl() {
    let mut perl = Perl::new();

    let or_before = PpHook::current(opcode::OP_OR) as usize;
    unsafe {
        assert!(OR.install(&perl, opcode::OP_OR, hook_or));
        assert!(AND.install(&perl, opcode::OP_AND, hook_and));
        assert!(COND.install(&perl, opcode::OP_COND_EXPR, hook_cond));
        assert!(XOR.install(&perl, opcode::OP_XOR, hook_xor));
    }
    // The table entry is the hook while it is installed.
    assert_eq!(PpHook::current(opcode::OP_OR) as usize, hook_or as PpAddr as usize);
    assert_ne!(or_before, hook_or as PpAddr as usize);

    let empty: &[&str] = &[];
    assert_eq!(perl.parse(&["", "-e", SCRIPT], empty), 0);
    assert!(perl.stack_top().is_none(), "nothing on the stack between parse and run");

    // The compiled program: ops carry the hook, logops are told from
    // the op-class table exactly as `op_class` tells them, and each
    // has somewhere to jump.
    let root = perl.main_root().expect("main program");
    let mut ors = 0;
    let mut logops = 0;
    for op in root.walk() {
        if op.opcode() == Some(opcode::OP_OR) {
            ors += 1;
            assert_eq!(op.ppaddr().map(|f| f as usize), Some(hook_or as PpAddr as usize));
            assert_eq!(op.want(), Some(if ors <= 3 { Want::Scalar } else { Want::Void }));
        }
        #[cfg(perlapi_ver26)]
        assert_eq!(
            op.is_logop(&perl),
            op.class(&perl) == OPclass::OPclass_LOGOP,
            "is_logop disagrees with op_class for {:?}",
            op.name()
        );
        if op.is_logop(&perl) {
            logops += 1;
            assert!(op.other(&perl).is_some());
        } else {
            assert!(op.other(&perl).is_none());
        }
    }
    assert_eq!(ors, 4, "`||` in the main program");
    assert!(logops >= 5);

    ACTIVE.store(true, Ordering::Relaxed);
    assert_eq!(perl.run(), 0);
    ACTIVE.store(false, Ordering::Relaxed);

    let logop = |op, left, want, gimme| Seen::Logop { op, left, want, gimme };
    let scalar = Some(Want::Scalar);
    let events = std::mem::take(&mut *EVENTS.lock().unwrap());
    assert_eq!(
        events,
        [
            // $r[0] = $t || 7
            logop(opcode::OP_OR, true, scalar, Want::Scalar),
            // $r[1] = $f || 7
            logop(opcode::OP_OR, false, scalar, Want::Scalar),
            Seen::Right(7),
            // $r[2] = $f || 0
            logop(opcode::OP_OR, false, scalar, Want::Scalar),
            Seen::Right(0),
            // $r[3] = $t && 9
            logop(opcode::OP_AND, true, scalar, Want::Scalar),
            Seen::Right(9),
            // $r[4] = $f ? 1 : 2
            logop(opcode::OP_COND_EXPR, false, scalar, Want::Scalar),
            // $obj || note(100)
            logop(opcode::OP_OR, true, Some(Want::Void), Want::Void),
            // last_or(...): the sub's last statement takes the
            // caller's context.
            logop(opcode::OP_OR, false, None, Want::List),
            Seen::Right(0),
            logop(opcode::OP_OR, true, None, Want::Scalar),
            logop(opcode::OP_OR, true, None, Want::Void),
        ]
    );
    assert_eq!(NOT_LOGOP.load(Ordering::Relaxed), 0);
    assert_eq!(LOST_REDIRECTS.load(Ordering::Relaxed), 0);
    REDIRECTED.with(|r| assert!(r.borrow().is_empty(), "every redirected op was put back"));

    // The `||` hook asked the object once and the original did not
    // ask again; the `xor` hook asked each of its two operands once,
    // twice over. `note` ran once, from the `?:` hook, and not as the
    // right-hand side of `$obj || ...`.
    assert_eq!(XORS.load(Ordering::Relaxed), 2);
    assert_eq!(iv_of(&perl, "main::asked"), 1 + 2 * 2);
    assert!(perl.get_sv("main::x", 0).unwrap().is_true(&perl), "true xor false");
    assert!(!perl.get_sv("main::y", 0).unwrap().is_true(&perl), "true xor true");
    assert_eq!(iv_of(&perl, "main::noted"), 1);

    // Redirecting single ops did not disturb the program.
    let ret = perl.call_pv("main::r_joined", &[], Want::Scalar).expect("r_joined");
    assert_eq!(string_of(&perl, ret[0]), "5,7,0,9,2");

    // ── call_sv / call_pv ────────────────────────────────────────
    let args = [Sv::new_iv(&perl, 3), Sv::new_iv(&perl, 4)];
    let ret = perl.call_pv("main::add", &args, Want::Scalar).expect("add");
    assert_eq!(ret.len(), 1);
    assert_eq!(ret[0].iv(&perl), 7);
    // An unqualified name is looked up in main.
    let ret = perl.call_pv("add", &args, Want::Scalar).expect("add");
    assert_eq!(ret[0].iv(&perl), 7);

    let ret = perl.call_pv("main::many", &[], Want::List).expect("many");
    assert_eq!(ret.iter().map(|sv| sv.iv(&perl)).collect::<Vec<_>>(), [1, 2, 3]);
    let ret = perl.call_pv("main::many", &[], Want::Scalar).expect("many");
    assert_eq!(ret.len(), 1);
    assert_eq!(ret[0].iv(&perl), 3);
    let ret = perl.call_pv("main::many", &[], Want::Void).expect("many");
    assert!(ret.is_empty());

    let last_ctx = |perl: &Perl| string_of(perl, perl.get_sv("main::last_ctx", 0).unwrap());
    for (want, name) in [(Want::List, "list"), (Want::Scalar, "scalar"), (Want::Void, "void")] {
        perl.call_pv("main::ctx", &[], want).expect("ctx");
        assert_eq!(last_ctx(&perl), name);
    }

    // `die` comes back as Err, with `$@` set as after an eval...
    let died = perl.call_pv("main::boom", &[], Want::Scalar).expect_err("boom dies");
    assert_eq!(died.message(&perl), "boom\n");
    assert_eq!(format!("{died:?}"), r#"Died("boom\n")"#);
    assert!(perl.get_sv("main::@", 0).unwrap().is_true(&perl));
    // ...and the next successful call clears it.
    perl.call_pv("main::add", &args, Want::Void).expect("add");
    assert!(!perl.get_sv("main::@", 0).unwrap().is_true(&perl));

    let died = perl.call_pv("main::no_such_sub", &[], Want::List).expect_err("no such sub");
    assert!(died.message(&perl).contains("Undefined subroutine"), "{died:?}");

    // A code reference.
    let cb = perl.get_sv("main::cb", 0).expect("$cb");
    assert!(cb.is_ok() && cb.is_rok() && !cb.has_amagic() && !cb.is_gmagical());
    let words = [Sv::new_pv(&perl, "x"), Sv::new_pv(&perl, "y")];
    let ret = perl.call_sv(cb, &words, Want::Scalar).expect("$cb->()");
    assert_eq!(string_of(&perl, ret[0]), "x-y");

    // SV truth and flags.
    assert!(perl.bool_sv(true).is_true(&perl));
    assert!(!perl.bool_sv(false).is_true(&perl));
    assert!(perl.bool_sv(false).is_ok());
    assert!(!Sv::new_iv(&perl, 0).is_true(&perl));
    assert!(Sv::new_pv(&perl, "0.0").is_true(&perl));
    let undef = unsafe { Sv::from_raw_unchecked(sv_undef_ptr(perl.as_ptr())) };
    assert!(!undef.is_ok() && !undef.is_true(&perl) && !undef.is_rok());

    // Every call left the stack as it found it.
    assert!(perl.stack_top().is_none());

    // Uninstalling puts perl's own function back in the table.
    unsafe { OR.uninstall(&perl) };
    assert_eq!(PpHook::current(opcode::OP_OR) as usize, or_before);
}
