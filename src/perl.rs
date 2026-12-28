//! `Perl` — RAII-managed wrapper around `*mut PerlInterpreter`.
//!
//! See `docs/plan/README.md` §3.4 for the design rationale (`NonNull` to
//! encode the non-null invariant at the safe boundary while keeping
//! pointer-style aliasing for the FFI layer).

use std::env;
use std::ffi::CString;
use std::os::raw::{c_char, c_int};
use std::ptr;
use std::ptr::NonNull;

use libperl_sys::{CV, PerlInterpreter, Perl_newXS, perl_alloc, perl_construct, perl_destruct, perl_parse};

/// A live Perl interpreter. Allocated by `perl_alloc` and torn down by
/// `perl_destruct` on drop.
///
/// The `my_perl` field is `NonNull<PerlInterpreter>` so that the
/// "interpreter is never null" invariant is encoded in the type.
/// FFI calls extract a raw pointer via [`Perl::as_ptr`] — that's the
/// boundary where Rust's safe-typed world meets the C ABI.
pub struct Perl {
    my_perl: NonNull<PerlInterpreter>,
    /// What `perl_parse` was given; perl keeps pointing at both for
    /// the interpreter's whole life (see [`ArgBlock`]).
    args: ArgBlock,
    env: ArgBlock,
}

// `NonNull<T>` is automatically `!Send !Sync`, which matches the Perl
// convention of "1 interpreter = 1 thread". No `unsafe impl Send/Sync`
// is provided.

impl Perl {
    /// Allocate and construct a fresh interpreter. Panics on allocation
    /// failure (typically OOM, very rare).
    pub fn new() -> Self {
        let raw = unsafe { perl_alloc() };
        let my_perl = NonNull::new(raw)
            .expect("perl_alloc returned null (out of memory?)");
        unsafe { perl_construct(my_perl.as_ptr()) };
        Perl {
            my_perl,
            args: ArgBlock::empty(),
            env: ArgBlock::empty(),
        }
    }

    /// Raw pointer for FFI. The conventional name is `my_perl` at the
    /// call site — see `docs/plan/README.md` §3.8 for naming rules.
    #[inline]
    pub fn as_ptr(&self) -> *mut PerlInterpreter {
        self.my_perl.as_ptr()
    }

    /// Wrap a raw `*mut PerlInterpreter` as a borrowed `Perl`.
    ///
    /// # Safety
    /// - `p` must point to a live, valid interpreter.
    /// - The returned `Perl` MUST NOT be dropped: its `Drop` runs
    ///   `perl_destruct`, tearing down an interpreter this constructor
    ///   does not own. The intended usage is to wrap in
    ///   `core::mem::ManuallyDrop` immediately. The `#[xs_sub]`
    ///   proc-macro does this when a body declares a `my_perl: &Perl`
    ///   first parameter.
    pub unsafe fn from_raw_unchecked(p: *mut PerlInterpreter) -> Self {
        // Non-threaded builds: the `#[xs_sub]` proc-macro passes a
        // null `my_perl` stub here. That's fine — every FFI call goes
        // through `thx_call!`, which in non-threaded mode discards
        // the `Perl` argument before invoking the bare libperl-sys
        // function. So `as_ptr()` is never actually dereferenced;
        // a dangling sentinel works as a placeholder.
        //
        // Threaded builds: a null pointer here is a programming
        // error (callers must hand over a live interpreter). Callers
        // get the same `dangling()` sentinel rather than a panic, so
        // the failure surfaces at the first FFI deref instead of at
        // construction — matches the rest of `unsafe`'s "garbage in,
        // segfault out" contract.
        let my_perl = NonNull::new(p).unwrap_or(NonNull::dangling());
        Perl {
            my_perl,
            args: ArgBlock::empty(),
            env: ArgBlock::empty(),
        }
    }

    /// `perl_parse` with an explicit args / envp slice.
    ///
    /// Both slices are copied into this `Perl` and stay valid until it
    /// is dropped: perl keeps `PL_origargv` / `PL_origenviron` pointing
    /// at them, and `$0 = ...` writes the new process title over the
    /// argument strings (truncated to their total length, as in a real
    /// perl process). Panics on an interior NUL byte, like `CString`.
    pub fn parse<S: AsRef<str>>(&mut self, args: &[S], envp: &[S]) -> i32 {
        self.args = ArgBlock::new(args.iter().map(|a| a.as_ref()));
        self.env = ArgBlock::new(envp.iter().map(|a| a.as_ref()));
        self.perl_parse_inner()
    }

    /// `perl_parse` driven from `std::env::args()` / `vars()`.
    pub fn parse_env_args(&mut self, args: env::Args, envp: env::Vars) -> i32 {
        let args: Vec<String> = args.collect();
        let envp: Vec<String> = envp.map(|(k, v)| format!("{k}={v}")).collect();
        self.parse(&args, &envp)
    }

    fn perl_parse_inner(&mut self) -> i32 {
        let argc = self.args.len() as c_int;
        let argv = self.args.as_mut_ptr();
        let envp = self.env.as_mut_ptr();
        unsafe { perl_parse(self.as_ptr(), Some(xs_init as XsInitFn), argc, argv, envp) }
    }

    /// `perl_run` — execute the parsed program's main body.
    ///
    /// Note the split this makes explicit: [`Perl::parse`] only
    /// *compiles* the program (`BEGIN` / `use` run, the main body
    /// does not), which is exactly the "parse-only" mode an
    /// introspection client wants — after `parse`, the whole
    /// symbol-table / OP-tree surface below is available without
    /// having executed the program. Call `run` only when execution
    /// is actually desired.
    pub fn run(&mut self) -> i32 {
        unsafe { libperl_sys::perl_run(self.as_ptr()) }
    }

    /// The CV of the main program (`PL_main_cv`). Its own
    /// `CvROOT` is empty — the main program's op tree hangs off
    /// [`main_root`](Perl::main_root) — but its pad is where the
    /// file-level lexicals and the anonymous subs written at file
    /// level live.
    pub fn main_cv(&self) -> Option<crate::Cv> {
        crate::Cv::from_raw(libperl_sys::PL_main_cv!(self.as_ptr()))
    }

    /// Root of the main program's op tree (`PL_main_root`). `None`
    /// before `parse`, and after `run` has finished and freed it.
    pub fn main_root(&self) -> Option<crate::Op> {
        crate::Op::from_raw(libperl_sys::PL_main_root!(self.as_ptr()))
    }

    /// First op of the main program in execution order
    /// (`PL_main_start`).
    pub fn main_start(&self) -> Option<crate::Op> {
        crate::Op::from_raw(libperl_sys::PL_main_start!(self.as_ptr()))
    }

    /// The op being executed (`PL_op`). Meaningful inside a pp hook
    /// or an XSUB; `None` when nothing is running.
    #[inline]
    pub fn current_op(&self) -> Option<crate::Op> {
        crate::Op::from_raw(libperl_sys::PL_op!(self.as_ptr()))
    }

    /// The statement being executed (`PL_curcop`): the COP of the
    /// last `nextstate` perl ran. During compilation this is
    /// `&PL_compiling` instead.
    #[inline]
    pub fn current_cop(&self) -> Option<crate::Cop> {
        crate::Cop::from_raw(libperl_sys::PL_curcop!(self.as_ptr()))
    }

    /// Run the pp function `f` on the interpreter as it stands, and
    /// return what it returns (the next op). This is the call a hook
    /// makes to carry on with a function it replaced through
    /// [`Op::set_ppaddr`](crate::Op::set_ppaddr); it hides the
    /// difference between threaded and non-threaded perls, whose pp
    /// functions take different arguments.
    ///
    /// # Safety
    /// `PL_op` and the stacks must be what `f` expects — in practice,
    /// call it from a pp function that was entered for the same op,
    /// before changing anything `f` reads.
    #[inline]
    pub unsafe fn call_pp(&self, f: crate::PpAddr) -> *mut libperl_sys::OP {
        unsafe {
            #[cfg(perl_useithreads)]
            {
                f(self.as_ptr())
            }
            #[cfg(not(perl_useithreads))]
            {
                f()
            }
        }
    }

    /// The value on top of the argument stack (`*PL_stack_sp`), or
    /// `None` when the current stack is empty.
    ///
    /// Inside a pp hook, before the original runs, this is the op's
    /// last operand: the left-hand side for `and` / `or` / `dor`, the
    /// condition for `cond_expr`, and — when the hook sits on the op
    /// *after* an expression (see
    /// [`Op::set_ppaddr`](crate::Op::set_ppaddr)) — the value that
    /// expression produced.
    ///
    /// Only a look: the value stays on the stack and its reference
    /// count is untouched. It is valid until the stack slot is popped
    /// or overwritten, so use it before calling the original.
    #[inline]
    pub fn stack_top(&self) -> Option<crate::Sv> {
        self.stack_peek(0)
    }

    /// The value `depth` entries below the top of the argument stack:
    /// `stack_peek(0)` is [`stack_top`](Perl::stack_top),
    /// `stack_peek(1)` the left operand of a binary op such as `xor`.
    /// `None` when the stack does not go that deep.
    ///
    /// The stack is not divided by op: asking deeper than the running
    /// op's own operands returns values that belong to enclosing
    /// expressions.
    #[inline]
    pub fn stack_peek(&self, depth: usize) -> Option<crate::Sv> {
        let p = self.as_ptr();
        let sp = libperl_sys::PL_stack_sp!(p);
        let base = libperl_sys::PL_stack_base!(p);
        if sp.is_null() || base.is_null() {
            return None;
        }
        // Slot 0 is a guard (`&PL_sv_undef`), never a value.
        let height = unsafe { sp.offset_from(base) };
        if height <= 0 || depth >= height as usize {
            return None;
        }
        crate::Sv::from_raw(unsafe { *sp.sub(depth) })
    }

    /// Replace the value on top of the argument stack with `sv`:
    /// [`set_stack_peek(0, sv)`](Perl::set_stack_peek).
    ///
    /// What a hook on a logical op does when the operand's truth must
    /// be asked only once (an object with overloaded `bool`, a tied
    /// scalar): ask it, then put [`bool_sv`](Perl::bool_sv) of the
    /// answer in its place before running the original, which then
    /// tests the plain boolean.
    ///
    /// # Safety
    /// As for [`set_stack_peek`](Perl::set_stack_peek). Note that the
    /// logical ops leave their operand on the stack as their own
    /// result when they do not jump (`$x = $a || $b` yields `$a`
    /// itself): replacing it changes what the expression returns
    /// unless the op is in void or boolean context.
    #[inline]
    pub unsafe fn set_stack_top(&self, sv: crate::Sv) {
        unsafe { self.set_stack_peek(0, sv) }
    }

    /// Replace the value `depth` entries below the top of the
    /// argument stack with `sv` — the slot
    /// [`stack_peek(depth)`](Perl::stack_peek) reads.
    ///
    /// A binary op such as `xor` has both operands on the stack when
    /// its pp function runs; a hook that asks each one's truth once
    /// replaces the left one at depth 1 and the right one at depth 0:
    ///
    /// ```no_run
    /// # use libperl_rs::*;
    /// /// Before the original `pp_xor`: left operand first, as perl
    /// /// evaluates them.
    /// unsafe fn ask_once(perl: &Perl) {
    ///     for depth in [1, 0] {
    ///         let Some(operand) = perl.stack_peek(depth) else { return };
    ///         let truth = operand.is_true(perl);
    ///         unsafe { perl.set_stack_peek(depth, perl.bool_sv(truth)) };
    ///     }
    /// }
    /// ```
    ///
    /// On a perl built with a reference-counted stack
    /// (`PERL_RC_STACK`) the slot owns a reference: this takes one on
    /// `sv` and releases the one on the old value, as
    /// `rpp_replace_at` does. Elsewhere it is a plain store.
    ///
    /// # Safety
    /// The stack must hold more than `depth` values (that is,
    /// `stack_peek(depth)` is `Some`), and whatever reads or pops the
    /// slot must be content with `sv` in place of the old value.
    #[inline]
    pub unsafe fn set_stack_peek(&self, depth: usize, sv: crate::Sv) {
        unsafe {
            let slot = libperl_sys::PL_stack_sp!(self.as_ptr()).sub(depth);
            #[cfg(perlapi_ver40)]
            {
                crate::thx_call!(self, rpp_replace_at_NN, slot, sv.as_ptr());
            }
            #[cfg(not(perlapi_ver40))]
            {
                *slot = sv.as_ptr();
            }
        }
    }

    /// The immortal true or false value (`boolSV`: `&PL_sv_yes` /
    /// `&PL_sv_no`).
    #[inline]
    pub fn bool_sv(&self, b: bool) -> crate::Sv {
        unsafe { crate::Sv::from_raw_unchecked(crate::thx_call!(self, boolSV, b)) }
    }

    /// The context the running op is in (`GIMME_V`): what the op was
    /// compiled for ([`Op::want`](crate::Op::want)) when the compiler
    /// knew, and otherwise the context the enclosing sub was called
    /// in. Outside any sub that leaves void context.
    ///
    /// Meaningful inside a pp hook or an XSUB.
    #[inline]
    pub fn gimme(&self) -> Want {
        #[cfg(perlapi_ver32)]
        let bits = unsafe { crate::thx_call!(self, Perl_gimme_V,) } as u32;
        // `Perl_gimme_V` is 5.32's; before it `GIMME_V` was the macro
        // `OP_GIMME(PL_op, block_gimme())`.
        #[cfg(not(perlapi_ver32))]
        let bits = match self.current_op().and_then(|op| op.want()) {
            Some(w) => w as u32,
            None => unsafe { crate::thx_call!(self, Perl_block_gimme,) as u32 },
        };
        Want::from_bits(bits).unwrap_or(Want::Void)
    }

    /// Ask perl to keep `BEGIN` / `UNITCHECK` / `CHECK` blocks after
    /// they have run (`PL_savebegin`), so
    /// [`special_blocks`](Perl::special_blocks) can still find them.
    /// Without this perl frees each such block as soon as it returns.
    /// Call before `parse`; this is what `B::save_BEGINs` does.
    pub fn save_begin_blocks(&self, on: bool) {
        unsafe { *libperl_sys::PL_savebegin_ptr!(self.as_ptr()) = on as _ };
    }

    /// The phase blocks perl currently holds for `phase`, in the
    /// order perl stores them (`END` blocks are stored in the order
    /// they will run, i.e. last defined first).
    ///
    /// What is there depends on when you ask: `INIT` blocks are gone
    /// once they have run, `END` blocks stay until `perl_destruct`,
    /// and `BEGIN` / `UNITCHECK` / `CHECK` blocks are only kept when
    /// [`save_begin_blocks`](Perl::save_begin_blocks) was turned on
    /// first.
    ///
    /// # Reporting at the end of the run
    ///
    /// A tool that reports from an `END` block (or later) finds both
    /// lists empty: perl takes each `INIT` and `END` block off its
    /// list as it calls it, and frees it when it returns. To have
    /// them at report time, copy the lists while they are still
    /// full, and take a reference to each block so that it survives
    /// being run ([`Cv::refcnt_inc`](crate::Cv::refcnt_inc)):
    ///
    /// ```no_run
    /// # use libperl_rs::*;
    /// # let perl = Perl::new();
    /// let keep = |phase| -> Vec<Cv> {
    ///     perl.special_blocks(phase).iter().map(Cv::refcnt_inc).collect()
    /// };
    /// let inits = keep(Phase::Init);
    /// let ends = keep(Phase::End);
    /// ```
    ///
    /// The moment to do this is after the program has been compiled
    /// and before the first `INIT` block runs. An embedder has it
    /// between `parse` and `run`. An XS module loaded with `-M` or
    /// `use` gets it from an `INIT` block of its own, calling into
    /// the module: the module is compiled before the program, so its
    /// block is the first to run, and by then the lists are complete
    /// (a block that a later `require` or string eval adds is the
    /// exception).
    ///
    /// Without the references the copied handles dangle as soon as
    /// the blocks have run — unless
    /// [`save_begin_blocks`](Perl::save_begin_blocks) is on, which as
    /// a side effect stops perl from freeing `INIT` and `END` blocks
    /// too. Do not rely on that; take the references.
    pub fn special_blocks(&self, phase: Phase) -> Vec<crate::Cv> {
        let p = self.as_ptr();
        let pick = |live: *mut libperl_sys::AV, saved: *mut libperl_sys::AV| {
            if saved.is_null() { live } else { saved }
        };
        let av = match phase {
            Phase::Begin => pick(
                libperl_sys::PL_beginav!(p),
                libperl_sys::PL_beginav_save!(p),
            ),
            Phase::UnitCheck => pick(
                libperl_sys::PL_unitcheckav!(p),
                libperl_sys::PL_unitcheckav_save!(p),
            ),
            Phase::Check => pick(
                libperl_sys::PL_checkav!(p),
                libperl_sys::PL_checkav_save!(p),
            ),
            Phase::Init => libperl_sys::PL_initav!(p),
            Phase::End => libperl_sys::PL_endav!(p),
        };
        if av.is_null() {
            return Vec::new();
        }
        let av = unsafe { crate::Av::from_raw_unchecked(av) };
        av.iter(self)
            .flatten()
            .filter_map(|sv| match sv.kind() {
                crate::SvKind::Code(cv) => Some(cv),
                _ => None,
            })
            .collect()
    }

    /// `gv_stashpv` — look up the stash (symbol table hash) of
    /// package `pack`, e.g. `"main"` or `"Foo::Bar"`. `None` when the
    /// package does not exist (with `flags = 0`; pass `GV_ADD`-style
    /// flags to autovivify).
    pub fn gv_stashpv(&self, pack: &str, flags: i32) -> Option<crate::Hv> {
        let name = CString::new(pack).ok()?;
        let hv = unsafe {
            crate::thx_call!(self, Perl_gv_stashpv, name.as_ptr(), flags as _)
        };
        if hv.is_null() {
            None
        } else {
            Some(unsafe { crate::Hv::from_raw_unchecked(hv) })
        }
    }

    /// `get_sv` — look up a package scalar by name (`"main::0"`,
    /// `"Foo::bar"`; unqualified names resolve in `main`). `None`
    /// when it does not exist (with `flags = 0`).
    pub fn get_sv(&self, name: &str, flags: i32) -> Option<crate::Sv> {
        let name = CString::new(name).ok()?;
        let sv = unsafe {
            crate::thx_call!(self, Perl_get_sv, name.as_ptr(), flags as _)
        };
        crate::Sv::from_raw(sv)
    }
}

/// The context an expression is evaluated in: what [`Perl::gimme`]
/// and [`Op::want`](crate::Op::want) report, and what
/// [`Perl::call_sv`] is told to call a sub in.
///
/// The discriminants are perl's own `G_VOID` / `G_SCALAR` / `G_LIST`
/// (the same numbers as `OPf_WANT_VOID` / `_SCALAR` / `_LIST`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Want {
    /// The value is thrown away.
    Void = libperl_sys::OPf_WANT_VOID as u8,
    /// One value is wanted.
    Scalar = libperl_sys::OPf_WANT_SCALAR as u8,
    /// Any number of values is wanted.
    List = libperl_sys::OPf_WANT_LIST as u8,
}

impl Want {
    /// From the `OPf_WANT` bits of an `op_flags` or the `G_WANT` bits
    /// of a gimme value; other bits are ignored. `None` when the bits
    /// are 0, perl's "not known until run time".
    #[inline]
    pub fn from_bits(bits: u32) -> Option<Want> {
        match bits & libperl_sys::OPf_WANT {
            libperl_sys::OPf_WANT_VOID => Some(Want::Void),
            libperl_sys::OPf_WANT_SCALAR => Some(Want::Scalar),
            libperl_sys::OPf_WANT_LIST => Some(Want::List),
            _ => None,
        }
    }
}

/// The compile/run phases whose blocks perl keeps in a list —
/// argument of [`Perl::special_blocks`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase {
    /// `BEGIN { ... }` (and every `use`).
    Begin,
    /// `UNITCHECK { ... }`.
    UnitCheck,
    /// `CHECK { ... }`.
    Check,
    /// `INIT { ... }`.
    Init,
    /// `END { ... }`.
    End,
}

impl Phase {
    /// Every phase, in the order perl runs them.
    pub const ALL: [Phase; 5] = [
        Phase::Begin,
        Phase::UnitCheck,
        Phase::Check,
        Phase::Init,
        Phase::End,
    ];
}

impl Default for Perl {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Perl {
    fn drop(&mut self) {
        unsafe { perl_destruct(self.as_ptr()) };
    }
}

// ─── xs_init / DynaLoader bootstrap ────────────────────────────────

unsafe extern "C" {
    #[cfg(perl_useithreads)]
    fn boot_DynaLoader(perl: *mut PerlInterpreter, cv: *mut CV);
    #[cfg(not(perl_useithreads))]
    fn boot_DynaLoader(cv: *mut CV);
}

#[cfg(perl_useithreads)]
type XsInitFn = extern "C" fn(*mut PerlInterpreter);
#[cfg(not(perl_useithreads))]
type XsInitFn = extern "C" fn();

#[cfg(perl_useithreads)]
extern "C" fn xs_init(my_perl: *mut PerlInterpreter) {
    let name = c"DynaLoader::boot_DynaLoader".as_ptr();
    let file = c"libperl-rs".as_ptr();
    unsafe { Perl_newXS(my_perl, name, Some(boot_DynaLoader), file) };
}

#[cfg(not(perl_useithreads))]
extern "C" fn xs_init() {
    let name = c"DynaLoader::boot_DynaLoader".as_ptr();
    let file = c"libperl-rs".as_ptr();
    unsafe { Perl_newXS(name, Some(boot_DynaLoader), file) };
}

// ─── argv / envp storage ───────────────────────────────────────────

/// Strings for `perl_parse`, laid out like a process's real `argv` /
/// `environ`: one contiguous block of NUL-terminated strings plus a
/// NULL-terminated pointer array.
///
/// perl does not copy either. `PL_origargv` / `PL_origenviron` keep
/// pointing at them for the interpreter's whole life, and assigning
/// `$0` (`S_set_dollarzero` in mg.c) writes the new process title over
/// `PL_origargv[0]` and sets `PL_origargv[1..]` to NULL. `perl_parse`
/// sizes that scratch area (`PL_origalen`) by how far the argument
/// strings sit back to back, with a heuristic that also accepts gaps
/// of up to a pointer size — separately allocated `CString`s could be
/// taken for contiguous by accident and then overwritten past their
/// ends. Keeping every string in one block, and the pointer array
/// owned and writable, makes those writes land where perl expects.
struct ArgBlock {
    /// The strings, each with its NUL; empty for no strings. Never
    /// read from Rust — it is the storage `ptrs` points into.
    #[allow(dead_code)]
    bytes: Box<[u8]>,
    /// One pointer per string into `bytes`, then NULL.
    ptrs: Vec<*mut c_char>,
}

impl ArgBlock {
    /// The placeholder a `Perl` holds until `parse` fills it in.
    ///
    /// Must not allocate: `#[xs_sub]` and `#[perl_hook]` build a
    /// borrowed `Perl` (inside `ManuallyDrop`, so never dropped) on
    /// every call, and anything allocated here would leak each time.
    /// `parse` always replaces it via [`ArgBlock::new`] before the
    /// pointer array is handed to perl.
    fn empty() -> Self {
        ArgBlock {
            bytes: Box::new([]),
            ptrs: Vec::new(),
        }
    }

    fn new<'a>(items: impl Iterator<Item = &'a str>) -> Self {
        let mut bytes = Vec::new();
        let mut starts = Vec::new();
        for s in items {
            // CString validates the interior-NUL rule (panics like the
            // previous `CString::new(..).unwrap()` did).
            let c = CString::new(s).unwrap();
            starts.push(bytes.len());
            bytes.extend_from_slice(c.as_bytes_with_nul());
        }
        // Box first: the pointers must refer to the final heap block.
        let bytes: Box<[u8]> = bytes.into_boxed_slice();
        let base = bytes.as_ptr() as *mut c_char;
        let mut ptrs: Vec<*mut c_char> = starts.iter().map(|&o| base.wrapping_add(o)).collect();
        ptrs.push(ptr::null_mut());
        ArgBlock { bytes, ptrs }
    }

    /// Number of strings (`argc`).
    fn len(&self) -> usize {
        self.ptrs.len().saturating_sub(1)
    }

    /// The NULL-terminated pointer array, for `perl_parse`.
    fn as_mut_ptr(&mut self) -> *mut *mut c_char {
        self.ptrs.as_mut_ptr()
    }
}

// ─── perl_call! macro ──────────────────────────────────────────────

/// Wrap a `Perl_*` (bindgen) function call so the source compiles
/// against both threaded and non-threaded Perl without `cfg`.
///
/// In threaded builds, `$my_perl` is prepended as the first argument.
/// In non-threaded builds, `$my_perl` is type-checked, evaluated once,
/// and discarded.
///
/// ```ignore
/// let my_perl = perl.as_ptr();
/// let cv = perl_call!(my_perl, Perl_newXS(name.as_ptr(), sub, file.as_ptr()));
/// ```
///
/// (See `docs/plan/README.md` §3.6 for the argument-form rationale and
/// hygiene constraints that prevent a no-arg variant.)
#[cfg(perl_useithreads)]
#[macro_export]
macro_rules! perl_call {
    ($my_perl:expr, $f:ident ( $($arg:expr),* $(,)? )) => {{
        let __my_perl: *mut $crate::PerlInterpreter = $my_perl;
        unsafe { $crate::$f(__my_perl, $($arg),*) }
    }};
}

#[cfg(not(perl_useithreads))]
#[macro_export]
macro_rules! perl_call {
    ($my_perl:expr, $f:ident ( $($arg:expr),* $(,)? )) => {{
        // type-check + evaluate-once for source portability with the
        // threaded form, then discard in non-threaded
        let _: *mut $crate::PerlInterpreter = $my_perl;
        unsafe { $crate::$f($($arg),*) }
    }};
}

#[cfg(test)]
mod tests {
    use super::ArgBlock;

    /// A borrowed `Perl` is built per XS / hook call and never
    /// dropped, so its placeholder blocks must own no heap memory.
    #[test]
    fn empty_arg_block_owns_no_heap() {
        let b = ArgBlock::empty();
        assert_eq!(b.ptrs.capacity(), 0);
        assert_eq!(b.bytes.len(), 0);
        assert_eq!(b.len(), 0);
    }

    #[test]
    fn arg_block_is_null_terminated() {
        let b = ArgBlock::new(["a", "bc"].into_iter());
        assert_eq!(b.len(), 2);
        assert!(b.ptrs[2].is_null());
    }
}
