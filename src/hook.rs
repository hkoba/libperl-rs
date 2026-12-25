//! Hooks into the interpreter's op machinery: replace the function
//! that runs an op type ([`PpHook`]), wrap the function that checks
//! an op type as it is compiled ([`CheckHook`]), and get told when an
//! op is freed ([`OpFreeHook`]). These are the entry points coverage
//! tools, profilers and tracers are built on (GH-31).
//!
//! All three follow the same shape:
//!
//! 1. a `static` slot that remembers what was there before,
//! 2. a hook function written with [`#[perl_hook]`](crate::perl_hook),
//!    which gives it the right C signature on threaded and
//!    non-threaded perls alike,
//! 3. `SLOT.install(..)` once, and `SLOT.call_original(..)` inside the
//!    hook to chain.
//!
//! ```no_run
//! use libperl_rs::*;
//! use std::sync::atomic::{AtomicUsize, Ordering};
//!
//! static STATEMENTS: AtomicUsize = AtomicUsize::new(0);
//! static NEXTSTATE: PpHook = PpHook::new();
//!
//! #[perl_hook]
//! fn count_statement(perl: &Perl) -> *mut OP {
//!     STATEMENTS.fetch_add(1, Ordering::Relaxed);
//!     unsafe { NEXTSTATE.call_original(perl) }
//! }
//!
//! let mut perl = Perl::new();
//! unsafe { NEXTSTATE.install(&perl, opcode::OP_NEXTSTATE, count_statement) };
//! perl.parse(&["", "-e", "print 1; print 2"], &[]);
//! perl.run();
//! ```
//!
//! A hook is called from C. It must not unwind: a panic inside one
//! aborts the process.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

#[cfg(perl_useithreads)]
use libperl_sys::PerlInterpreter;
use libperl_sys::{OP, PL_ppaddr, Perl_check_t, opcode};

use crate::Perl;

/// A pp function: runs one op and returns the next op to run. The
/// element type of `PL_ppaddr`, and what [`#[perl_hook]`](crate::perl_hook)
/// makes of `fn(perl: &Perl) -> *mut OP`.
#[cfg(perl_useithreads)]
pub type PpAddr = unsafe extern "C" fn(*mut PerlInterpreter) -> *mut OP;
/// A pp function: runs one op and returns the next op to run. The
/// element type of `PL_ppaddr`, and what [`#[perl_hook]`](crate::perl_hook)
/// makes of `fn(perl: &Perl) -> *mut OP`.
#[cfg(not(perl_useithreads))]
pub type PpAddr = unsafe extern "C" fn() -> *mut OP;

/// An op checker: called with each freshly built op of its type,
/// returns the op to use in its place. The element type of
/// `PL_check`, and what [`#[perl_hook]`](crate::perl_hook) makes of
/// `fn(perl: &Perl, op: *mut OP) -> *mut OP`.
#[cfg(perl_useithreads)]
pub type OpChecker = unsafe extern "C" fn(*mut PerlInterpreter, *mut OP) -> *mut OP;
/// An op checker: called with each freshly built op of its type,
/// returns the op to use in its place. The element type of
/// `PL_check`, and what [`#[perl_hook]`](crate::perl_hook) makes of
/// `fn(perl: &Perl, op: *mut OP) -> *mut OP`.
#[cfg(not(perl_useithreads))]
pub type OpChecker = unsafe extern "C" fn(*mut OP) -> *mut OP;

/// An op-free callback (`PL_opfreehook`): called with each op just
/// before perl frees it. What [`#[perl_hook]`](crate::perl_hook)
/// makes of `fn(perl: &Perl, op: *mut OP)`.
#[cfg(perl_useithreads)]
pub type OpFreeFn = unsafe extern "C" fn(*mut PerlInterpreter, *mut OP);
/// An op-free callback (`PL_opfreehook`): called with each op just
/// before perl frees it. What [`#[perl_hook]`](crate::perl_hook)
/// makes of `fn(perl: &Perl, op: *mut OP)`.
#[cfg(not(perl_useithreads))]
pub type OpFreeFn = unsafe extern "C" fn(*mut OP);

const NO_OPCODE: u32 = u32::MAX;

/// Replaces the pp function of one op type and remembers the
/// original so the hook can chain to it. Meant to live in a `static`.
///
/// `PL_ppaddr` is one table per process, and perl copies the entry
/// into each op (`op_ppaddr`) when the op is built. So:
///
/// - the hook sees only ops compiled *after* [`install`](PpHook::install)
///   — install before `perl_parse`, or from an XS module's boot /
///   `import`, to see a whole program;
/// - it applies to every interpreter in the process;
/// - ops built while installed keep calling the hook even after
///   [`uninstall`](PpHook::uninstall), which is why the slot keeps the
///   original forever.
pub struct PpHook {
    orig: AtomicPtr<()>,
    opcode: AtomicU32,
}

impl PpHook {
    pub const fn new() -> Self {
        PpHook {
            orig: AtomicPtr::new(std::ptr::null_mut()),
            opcode: AtomicU32::new(NO_OPCODE),
        }
    }

    /// Make `hook` the pp function of `op`. Returns `false`, changing
    /// nothing, when this slot is already in use.
    ///
    /// # Safety
    /// `hook` must behave like a pp function: leave the stacks as the
    /// original would and return the next op — normally by returning
    /// [`call_original`](PpHook::call_original). No other thread may
    /// be compiling Perl code or touching `PL_ppaddr` meanwhile.
    pub unsafe fn install(&self, perl: &Perl, op: opcode, hook: PpAddr) -> bool {
        let _ = perl;
        if self
            .opcode
            .compare_exchange(NO_OPCODE, op as u32, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }
        unsafe {
            let slot = (&raw mut PL_ppaddr).cast::<Option<PpAddr>>().add(op as usize);
            let orig = (*slot).expect("PL_ppaddr entry is never null");
            self.orig.store(orig as *mut (), Ordering::SeqCst);
            *slot = Some(hook);
        }
        true
    }

    /// Put the original pp function back into `PL_ppaddr`. Ops built
    /// while the hook was installed still call it; the slot keeps
    /// serving [`call_original`](PpHook::call_original) for them.
    ///
    /// # Safety
    /// As for [`install`](PpHook::install). The hook function must
    /// stay loaded while any op built under it can still run.
    pub unsafe fn uninstall(&self, perl: &Perl) {
        let _ = perl;
        let op = self.opcode.load(Ordering::SeqCst);
        let orig = self.orig.load(Ordering::SeqCst);
        if op == NO_OPCODE || orig.is_null() {
            return;
        }
        unsafe {
            let slot = (&raw mut PL_ppaddr).cast::<Option<PpAddr>>().add(op as usize);
            *slot = Some(std::mem::transmute::<*mut (), PpAddr>(orig));
        }
    }

    /// Whether [`install`](PpHook::install) has run on this slot.
    #[inline]
    pub fn is_installed(&self) -> bool {
        !self.orig.load(Ordering::Relaxed).is_null()
    }

    /// Run the pp function this hook replaced, and return what it
    /// returns (the next op).
    ///
    /// # Safety
    /// Only from inside the hook installed through this slot, with the
    /// interpreter state as the hook received it. The slot must be
    /// installed.
    #[inline]
    pub unsafe fn call_original(&self, perl: &Perl) -> *mut OP {
        let orig = self.orig.load(Ordering::Relaxed);
        debug_assert!(!orig.is_null(), "PpHook::call_original before install");
        unsafe {
            let orig = std::mem::transmute::<*mut (), PpAddr>(orig);
            #[cfg(perl_useithreads)]
            {
                orig(perl.as_ptr())
            }
            #[cfg(not(perl_useithreads))]
            {
                let _ = perl;
                orig()
            }
        }
    }
}

impl Default for PpHook {
    fn default() -> Self {
        Self::new()
    }
}

/// Wraps the checker of one op type (`wrap_op_checker`): the hook is
/// called for every op of that type as perl compiles it, and can
/// inspect, annotate or replace it. Meant to live in a `static`.
///
/// Unlike [`PpHook`] this needs no cooperation from run time, costs
/// nothing per execution, and is the supported way for several
/// modules to hook the same op type.
pub struct CheckHook {
    next: UnsafeCell<Perl_check_t>,
}

// The cell is written once, by `wrap_op_checker` under
// `PL_check_mutex`, and only read afterwards.
unsafe impl Sync for CheckHook {}

impl CheckHook {
    pub const fn new() -> Self {
        CheckHook {
            next: UnsafeCell::new(None),
        }
    }

    /// Put `hook` in front of the current checker of `op`. Calling
    /// it again on the same slot does nothing (perl's own rule for
    /// `wrap_op_checker`).
    ///
    /// # Safety
    /// `hook` must return a valid op of the kind the caller of the
    /// checker expects — normally what
    /// [`call_original`](CheckHook::call_original) returns.
    pub unsafe fn install(&'static self, perl: &Perl, op: opcode, hook: OpChecker) {
        unsafe {
            crate::thx_call!(
                perl,
                Perl_wrap_op_checker,
                op as libperl_sys::Optype,
                Some(hook),
                self.next.get()
            );
        }
    }

    /// Run the checker this hook was put in front of.
    ///
    /// # Safety
    /// Only from inside the hook installed through this slot, passing
    /// on the op it received.
    #[inline]
    pub unsafe fn call_original(&self, perl: &Perl, op: *mut OP) -> *mut OP {
        unsafe {
            let next = (*self.next.get()).expect("CheckHook::call_original before install");
            #[cfg(perl_useithreads)]
            {
                next(perl.as_ptr(), op)
            }
            #[cfg(not(perl_useithreads))]
            {
                let _ = perl;
                next(op)
            }
        }
    }
}

impl Default for CheckHook {
    fn default() -> Self {
        Self::new()
    }
}

/// Registers a callback perl runs on every op it is about to free
/// (`PL_opfreehook`). Meant to live in a `static`.
///
/// This is how a tool that keys data by op address learns that an
/// address is about to be reused for a different op. The hook is per
/// interpreter and there is only one, so the slot remembers the
/// previous hook and [`call_previous`](OpFreeHook::call_previous)
/// chains to it.
pub struct OpFreeHook {
    prev: AtomicPtr<()>,
}

impl OpFreeHook {
    pub const fn new() -> Self {
        OpFreeHook {
            prev: AtomicPtr::new(std::ptr::null_mut()),
        }
    }

    /// Make `hook` the interpreter's op-free hook, remembering the one
    /// it replaces.
    ///
    /// # Safety
    /// `hook` must not free or keep the op, and should call
    /// [`call_previous`](OpFreeHook::call_previous). It runs during
    /// `perl_destruct` too, when most of the interpreter is gone.
    pub unsafe fn install(&self, perl: &Perl, hook: OpFreeFn) {
        unsafe {
            let slot = libperl_sys::PL_opfreehook_ptr!(perl.as_ptr()) as *mut Option<OpFreeFn>;
            let prev = *slot;
            self.prev.store(
                prev.map_or(std::ptr::null_mut(), |f| f as *mut ()),
                Ordering::SeqCst,
            );
            *slot = Some(hook);
        }
    }

    /// Put back the hook that [`install`](OpFreeHook::install)
    /// replaced (possibly none).
    ///
    /// # Safety
    /// Nothing else may have replaced the hook since `install`.
    pub unsafe fn uninstall(&self, perl: &Perl) {
        unsafe {
            let slot = libperl_sys::PL_opfreehook_ptr!(perl.as_ptr()) as *mut Option<OpFreeFn>;
            let prev = self.prev.swap(std::ptr::null_mut(), Ordering::SeqCst);
            *slot = if prev.is_null() {
                None
            } else {
                Some(std::mem::transmute::<*mut (), OpFreeFn>(prev))
            };
        }
    }

    /// Call the hook this one replaced, if there was one.
    ///
    /// # Safety
    /// Only from inside the hook installed through this slot, passing
    /// on the op it received.
    #[inline]
    pub unsafe fn call_previous(&self, perl: &Perl, op: *mut OP) {
        let prev = self.prev.load(Ordering::Relaxed);
        if prev.is_null() {
            return;
        }
        unsafe {
            let prev = std::mem::transmute::<*mut (), OpFreeFn>(prev);
            #[cfg(perl_useithreads)]
            {
                prev(perl.as_ptr(), op)
            }
            #[cfg(not(perl_useithreads))]
            {
                let _ = perl;
                prev(op)
            }
        }
    }
}

impl Default for OpFreeHook {
    fn default() -> Self {
        Self::new()
    }
}
