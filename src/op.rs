//! `Op` newtype — a non-null handle to a node of a Perl OP tree, plus
//! the iterators every OP-tree walker needs: execution order
//! ([`OpNextIter`], the `op_next` chain), one level of tree order
//! ([`OpSiblingIter`], the `OpSIBLING` chain) and a whole tree
//! ([`OpTreeIter`], preorder).
//!
//! This is the OP-tree slice of "Step 2" in `docs/plan/README.md`,
//! extracted from the raw layers that grew downstream
//! (perl-optree-analyzer `analyzer-capture/src/raw.rs` and
//! perl-LibPerlRs-PartialEval `partial-eval-engine/src/raw.rs`).
//!
//! Accessors delegate to macrogen-emitted official API where one
//! exists (`OpSIBLING`); the remaining hand-written struct reads are
//! the ones with no public C macro, same set as the `B` module uses:
//!
//! - `op_next`: direct member read (`B` does the same),
//! - `first()`: `cUNOPx(o)->op_first` equivalent behind an
//!   `OPf_KIDS` guard,
//! - `name()`: `OP_NAME` is on the macrogen skip list
//!   (`libperl-sys/skip-codegen.txt`), so it reads the `PL_op_name`
//!   table instead — again the `B` way.

use std::ffi::CStr;
use std::ptr::NonNull;

use libperl_sys::{OP, OPf_KIDS, PADOFFSET, PL_op_name, logop, opcode, pmop, unop};

// `OPclass` (and `Perl_op_class`) first appeared in perl 5.26.
#[cfg(perlapi_ver26)]
use libperl_sys::OPclass;

use crate::{Cop, Perl, PpAddr, Want};

/// The op-class field of a `PL_opargs` entry (`OA_CLASS_MASK` of
/// op.h) and the value it has for a LOGOP (`OA_LOGOP`). Both are
/// shift expressions in C, which bindgen does not carry over; the
/// values are the same on every perl this crate supports.
const OA_CLASS_MASK: u32 = 15 << 8;
const OA_LOGOP: u32 = 3 << 8;

/// Non-null pointer to a Perl `OP`. Same ABI as `*mut OP`.
///
/// Like [`Sv`](crate::Sv), an `Op` does not own its referent —
/// dropping it is a no-op. OP lifetimes follow their owning CV
/// (`perl_destruct` / `op_free` invalidate them), which the type does
/// not track; keep walks inside the scope where the CV is known live.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct Op(NonNull<OP>);

impl Op {
    /// Wrap a raw OP pointer without checking for null.
    ///
    /// # Safety
    /// Caller must guarantee `p` is non-null and points to a valid OP
    /// for at least the lifetime of the resulting `Op`.
    #[inline]
    pub unsafe fn from_raw_unchecked(p: *const OP) -> Self {
        debug_assert!(!p.is_null(), "Op::from_raw_unchecked received a null pointer");
        Op(unsafe { NonNull::new_unchecked(p as *mut OP) })
    }

    /// Wrap a raw OP pointer, returning `None` on null input. Takes
    /// `*const OP` because that is what tree sources like
    /// [`Cv::root`](crate::Cv::root) / [`Cv::start`](crate::Cv::start)
    /// hand out.
    #[inline]
    pub fn from_raw(p: *const OP) -> Option<Self> {
        NonNull::new(p as *mut OP).map(Op)
    }

    /// Raw pointer for FFI calls.
    #[inline]
    pub fn as_ptr(&self) -> *mut OP {
        self.0.as_ptr()
    }

    /// The op's type as a plain integer. The underlying bitfield is
    /// `u16` on modern Perl but `u32` on 5.30 and older — normalising
    /// to `u32` here keeps callers version-portable.
    #[inline]
    pub fn op_type_raw(&self) -> u32 {
        unsafe { (*self.0.as_ptr()).op_type() as u32 }
    }

    /// The op's type as the `opcode` enum, or `None` for
    /// out-of-range values (custom ops).
    ///
    /// This is the form to `match` on in a tree walk — an integer
    /// compare, where [`name`](Op::name) costs a `strlen` plus a
    /// string compare per op:
    ///
    /// ```no_run
    /// # use libperl_rs::*;
    /// fn count_statements(op: Op) -> usize {
    ///     let own = match op.opcode() {
    ///         Some(opcode::OP_NEXTSTATE | opcode::OP_DBSTATE) => 1,
    ///         _ => 0,
    ///     };
    ///     own + op.kids().map(count_statements).sum::<usize>()
    /// }
    /// ```
    #[inline]
    pub fn opcode(&self) -> Option<opcode> {
        opcode::try_from(self.op_type_raw()).ok()
    }

    /// The op's name (`"nextstate"`, `"add"`, ...) from the
    /// `PL_op_name` table, or `None` for out-of-range op types. For
    /// display; to branch on the op type use [`opcode`](Op::opcode).
    pub fn name(&self) -> Option<&'static str> {
        // Range-validate through the opcode enum first; indexing the
        // static table with an arbitrary op_type would walk off the end
        // for custom ops.
        self.opcode()?;
        let p = unsafe { PL_op_name[self.op_type_raw() as usize] };
        unsafe { CStr::from_ptr(p) }.to_str().ok()
    }

    /// `op_flags` (`OPf_KIDS` and friends).
    #[inline]
    pub fn flags(&self) -> u8 {
        unsafe { (*self.0.as_ptr()).op_flags }
    }

    /// `op_private`: the op-specific flag byte (`OPpLVAL_INTRO`,
    /// `OPpENTERSUB_AMPER`, ... — which bits mean what depends on the
    /// op type).
    #[inline]
    pub fn private(&self) -> u8 {
        unsafe { (*self.0.as_ptr()).op_private }
    }

    /// `op_targ`. What it holds depends on the op: for most ops the
    /// pad offset of the op's target or lexical, and for an op the
    /// optimiser nulled out (`OP_NULL`) the type the op used to have —
    /// see [`nulled_opcode`](Op::nulled_opcode) for that case.
    #[inline]
    pub fn targ(&self) -> PADOFFSET {
        unsafe { (*self.0.as_ptr()).op_targ }
    }

    /// For an op the optimiser nulled out, the type it had before:
    /// `Some(OP_NEXTSTATE)` for an ex-nextstate, `Some(OP_RV2AV)` for
    /// an ex-rv2av, and so on. `None` for a live op, and for an
    /// `OP_NULL` that never was anything else (`op_targ` is 0).
    ///
    /// ```no_run
    /// # use libperl_rs::*;
    /// /// The op's type, seeing through `OP_NULL`.
    /// fn original(op: Op) -> Option<opcode> {
    ///     op.nulled_opcode().or_else(|| op.opcode())
    /// }
    /// ```
    pub fn nulled_opcode(&self) -> Option<opcode> {
        if self.op_type_raw() != opcode::OP_NULL as u32 {
            return None;
        }
        let was = self.targ() as u32;
        if was == 0 {
            return None;
        }
        opcode::try_from(was).ok()
    }

    /// Next op in execution order (`op_next`), or `None` at the end
    /// of the chain.
    #[inline]
    pub fn next(&self) -> Option<Op> {
        Op::from_raw(unsafe { (*self.0.as_ptr()).op_next })
    }

    /// Next sibling in tree order (official `OpSIBLING`: the
    /// `op_moresib` check terminates at the parent back-pointer on
    /// 5.26+ layouts), or `None` for the last sibling.
    #[inline]
    pub fn sibling(&self) -> Option<Op> {
        Op::from_raw(unsafe { libperl_sys::OpSIBLING(self.0.as_ptr()) })
    }

    /// First child (`cUNOPx(o)->op_first` equivalent), or `None` when
    /// the op has no kids (`OPf_KIDS` unset). No public C macro exists
    /// for this — the struct read matches what `B` does.
    #[inline]
    pub fn first(&self) -> Option<Op> {
        if (self.flags() as u32 & OPf_KIDS) == 0 {
            None
        } else {
            Op::from_raw(unsafe { (*(self.0.as_ptr() as *const unop)).op_first })
        }
    }

    /// Iterate this op's children in tree order (first child, then
    /// its siblings). Empty for kid-less ops.
    ///
    /// One level only. To visit a whole tree prefer
    /// [`walk`](Op::walk) to recursing over `kids()` by hand: the
    /// replacement code of `s///e` is not a kid of anything
    /// ([`pm_replroot`](Op::pm_replroot)), and a hand-written
    /// recursion skips it without any sign of trouble.
    #[inline]
    pub fn kids(&self) -> OpSiblingIter {
        OpSiblingIter { cur: self.first() }
    }

    /// The replacement side of a substitution, when it has to be
    /// computed (`op_pmreplroot` of the `subst` op): the root of a
    /// separate little tree holding the code of `s/.../.../e`, or the
    /// string expression of an interpolating `s/.../<$1>/`. `None`
    /// for every other op, and for a substitution whose replacement
    /// is a constant string.
    ///
    /// This tree is **not** among the op's [`kids`](Op::kids), so a
    /// walk over `kids()` alone misses the statements in it; use
    /// [`walk`](Op::walk), which includes it.
    ///
    /// Only answered for `OP_SUBST`: the field is a union, and on
    /// `split` (and `pushre` before 5.26) it holds a pad offset or a
    /// GV, not an op.
    pub fn pm_replroot(&self) -> Option<Op> {
        if self.op_type_raw() != opcode::OP_SUBST as u32 {
            return None;
        }
        Op::from_raw(unsafe { (*(self.0.as_ptr() as *const pmop)).op_pmreplrootu.op_pmreplroot })
    }

    /// Iterate the whole tree under (and including) this op in tree
    /// order (preorder): an op, then each of its [`kids`](Op::kids)
    /// with everything below it, then — for `s///e` — the replacement
    /// code ([`pm_replroot`](Op::pm_replroot)). This is the order of
    /// `B::walkoptree`, and follows the source text closely enough
    /// that statements come out in source order.
    ///
    /// The siblings of the starting op are not visited. Unlike
    /// [`next_iter`](Op::next_iter) the walk always terminates: tree
    /// links have no cycles.
    ///
    /// ```no_run
    /// # use libperl_rs::*;
    /// fn count_statements(root: Op) -> usize {
    ///     root.walk()
    ///         .filter(|op| matches!(op.opcode(), Some(opcode::OP_NEXTSTATE | opcode::OP_DBSTATE)))
    ///         .count()
    /// }
    /// ```
    #[inline]
    pub fn walk(&self) -> OpTreeIter {
        OpTreeIter {
            root: Some(*self),
            stack: Vec::new(),
        }
    }

    /// Iterate in execution order starting from (and including) this
    /// op, following `op_next` until null.
    ///
    /// Note: the static `op_next` chain of a finished sub is not
    /// acyclic — loop constructs point back to their condition — so an
    /// unbounded walk over arbitrary code may not terminate. Cap with
    /// `.take(n)` unless the code is known to be straight-line.
    #[inline]
    pub fn next_iter(&self) -> OpNextIter {
        OpNextIter { cur: Some(*self) }
    }

    /// The op's class (`Perl_op_class`, the same classification `B`
    /// exposes as `B::class`).
    ///
    /// Only on perl 5.26+ — `OPclass` and `op_class()` were both born
    /// there. Version-portable callers that only need COP detection
    /// should use [`Op::as_cop`] instead, which works on every
    /// supported perl.
    #[cfg(perlapi_ver26)]
    #[inline]
    pub fn class(&self, perl: &Perl) -> OPclass {
        unsafe { crate::thx_call!(perl, Perl_op_class, self.0.as_ptr()) }
    }

    /// Whether this op is laid out as a LOGOP — `and` / `or` / `dor`
    /// and their assigning forms, `cond_expr`, `grepwhile` /
    /// `mapwhile`, `range`, `once`, `entertry`, ... — and so has an
    /// [`other`](Op::other).
    ///
    /// Decided from perl's table of op classes (`PL_opargs`, the
    /// `OP_CLASS` of op.h) indexed by the op type: no call into
    /// libperl, so it is cheap enough for a pp hook that runs on every
    /// `&&`. A custom op is asked through [`class`](Op::class) on
    /// perl 5.26+, and is never a LOGOP to this function before that.
    #[inline]
    pub fn is_logop(&self, perl: &Perl) -> bool {
        let t = self.op_type_raw();
        if t == opcode::OP_CUSTOM as u32 {
            #[cfg(perlapi_ver26)]
            {
                return self.class(perl) == OPclass::OPclass_LOGOP;
            }
            #[cfg(not(perlapi_ver26))]
            {
                let _ = perl;
                return false;
            }
        }
        if opcode::try_from(t).is_err() {
            // Not an index into the table.
            return false;
        }
        let args = unsafe { *(&raw const libperl_sys::PL_opargs).cast::<u32>().add(t as usize) };
        args & OA_CLASS_MASK == OA_LOGOP
    }

    /// Where a logical op jumps when it does not fall through
    /// (`op_other` of a LOGOP): the right-hand side of `&&` / `||` /
    /// `//`, the "true" branch of `cond_expr`, the body of `grep` /
    /// `map`, and so on. `None` for ops that are not LOGOPs.
    ///
    /// Asks [`is_logop`](Op::is_logop), which is a table lookup, so
    /// this can be called from a pp hook on every execution.
    #[inline]
    pub fn other(&self, perl: &Perl) -> Option<Op> {
        if !self.is_logop(perl) {
            return None;
        }
        Op::from_raw(unsafe { (*(self.0.as_ptr() as *const logop)).op_other })
    }

    /// [`other`](Op::other) without asking whether the op is a LOGOP.
    ///
    /// For a pp hook, which knows what it runs on: a hook installed
    /// on `OP_OR` is only ever entered for `or` ops, so the question
    /// `other` asks on every call has one answer.
    ///
    /// # Safety
    /// The op must be a LOGOP ([`is_logop`](Op::is_logop)). On any
    /// other op this reads past the end of a smaller struct or
    /// returns a field that is not an op.
    #[inline]
    pub unsafe fn other_unchecked(&self) -> Option<Op> {
        Op::from_raw(unsafe { (*(self.0.as_ptr() as *const logop)).op_other })
    }

    /// The pp function this op runs (`op_ppaddr`). Perl copies it
    /// from `PL_ppaddr` when it builds the op, so it is normally the
    /// function of the op's type — or the hook a
    /// [`PpHook`](crate::PpHook) had installed at that moment.
    /// `None` only for an op that is not fully built.
    #[inline]
    pub fn ppaddr(&self) -> Option<PpAddr> {
        unsafe { (*self.0.as_ptr()).op_ppaddr }
    }

    /// Make this one op run `f` instead of its current pp function,
    /// and return what it ran before.
    ///
    /// Where a [`PpHook`](crate::PpHook) replaces the function of
    /// every op of a type, this redirects a single op. It is how a
    /// hook gets to see what an operand evaluates to: redirect the op
    /// that runs right after the operand, look at
    /// [`Perl::stack_top`] there, and carry on with the function that
    /// was replaced.
    ///
    /// ```no_run
    /// # use libperl_rs::*;
    /// # use std::cell::Cell;
    /// thread_local! { static SAVED: Cell<Option<(Op, PpAddr)>> = const { Cell::new(None) }; }
    ///
    /// #[perl_hook]
    /// fn after_operand(perl: &Perl) -> *mut OP {
    ///     let (op, orig) = SAVED.take().expect("redirected by watch()");
    ///     let _value = perl.stack_top();
    ///     unsafe {
    ///         op.set_ppaddr(orig); // one shot: put the op back
    ///         perl.call_pp(orig)
    ///     }
    /// }
    ///
    /// /// From the pp hook of `||`: watch the op that follows the
    /// /// right-hand side.
    /// fn watch(or_op: Op) {
    ///     let Some(after) = or_op.next() else { return };
    ///     if let Some(orig) = unsafe { after.set_ppaddr(after_operand) } {
    ///         SAVED.set(Some((after, orig)));
    ///     }
    /// }
    /// ```
    ///
    /// If the value returned here is lost, [`PpHook::current`] of the
    /// op's type gives a function to put back.
    ///
    /// # Safety
    /// `f` must behave like the pp function of this op's type: leave
    /// the stacks as it would and return the next op, normally by
    /// calling the replaced function through [`Perl::call_pp`]. `f`
    /// must stay loaded for as long as the op can run with it — the
    /// op is not told when a module is unloaded. The op must be live,
    /// and no other thread may be running it.
    ///
    /// The redirection lives in the op, which is shared by every
    /// call of the sub it belongs to (recursion included) and, under
    /// ithreads, is *not* copied when an interpreter is cloned: all
    /// threads run the same op.
    #[inline]
    pub unsafe fn set_ppaddr(&self, f: PpAddr) -> Option<PpAddr> {
        unsafe { std::mem::replace(&mut (*self.0.as_ptr()).op_ppaddr, Some(f)) }
    }

    /// The context this op was compiled for (the `OPf_WANT` bits of
    /// `op_flags`), or `None` when the compiler could not tell: the
    /// last statement of a sub, for instance, takes the context of
    /// each call. [`Perl::gimme`] resolves that case at run time for
    /// the op being executed.
    #[inline]
    pub fn want(&self) -> Option<Want> {
        Want::from_bits(self.flags() as u32)
    }

    /// Whether this op is a COP (`nextstate` / `dbstate`), including
    /// an optimized-away ex-COP (`OP_NULL` whose `op_targ` records the
    /// original type — the same mapping `op_class` applies).
    ///
    /// Decided from `op_type` / `op_targ` alone on every perl: no
    /// call into libperl, so it costs nothing on each op of a walk.
    #[inline]
    fn is_cop(&self) -> bool {
        matches!(
            self.nulled_opcode().or_else(|| self.opcode()),
            Some(opcode::OP_NEXTSTATE | opcode::OP_DBSTATE)
        )
    }

    /// View this op as a [`Cop`] when it is one (`nextstate` /
    /// `dbstate`), giving access to its file / line.
    ///
    /// Cheap enough for every op of a tree walk:
    /// `root.walk().filter_map(|op| op.as_cop(perl))`.
    #[inline]
    pub fn as_cop(&self, perl: &Perl) -> Option<Cop> {
        // `perl` is unused; kept so the signature stays as it was.
        let _ = perl;
        if self.is_cop() {
            Cop::from_raw(self.0.as_ptr() as *const libperl_sys::COP)
        } else {
            None
        }
    }
}

/// Execution-order iterator (`op_next` chain), yielded by
/// [`Op::next_iter`]. See the cycle caveat there.
pub struct OpNextIter {
    cur: Option<Op>,
}

impl Iterator for OpNextIter {
    type Item = Op;

    fn next(&mut self) -> Option<Op> {
        let op = self.cur?;
        self.cur = op.next();
        Some(op)
    }
}

/// Tree-order sibling iterator (`OpSIBLING` chain), yielded by
/// [`Op::kids`].
pub struct OpSiblingIter {
    cur: Option<Op>,
}

impl Iterator for OpSiblingIter {
    type Item = Op;

    fn next(&mut self) -> Option<Op> {
        let op = self.cur?;
        self.cur = op.sibling();
        Some(op)
    }
}

/// Whole-tree iterator in tree order (preorder), yielded by
/// [`Op::walk`].
pub struct OpTreeIter {
    /// The starting op, until it has been yielded. Kept apart from
    /// `stack` because its siblings must not be followed.
    root: Option<Op>,
    /// Ops still to visit; each stands for itself and the siblings
    /// after it.
    stack: Vec<Op>,
}

impl OpTreeIter {
    /// Queue what lies below `op`. Pushed in reverse, so the kids
    /// come off the stack before the `s///e` replacement code.
    fn descend(&mut self, op: Op) {
        if let Some(repl) = op.pm_replroot() {
            self.stack.push(repl);
        }
        if let Some(kid) = op.first() {
            self.stack.push(kid);
        }
    }
}

impl Iterator for OpTreeIter {
    type Item = Op;

    fn next(&mut self) -> Option<Op> {
        if let Some(root) = self.root.take() {
            self.descend(root);
            return Some(root);
        }
        let op = self.stack.pop()?;
        if let Some(sib) = op.sibling() {
            self.stack.push(sib);
        }
        self.descend(op);
        Some(op)
    }
}
