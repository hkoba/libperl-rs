//! Calling Perl code from Rust: [`Perl::call_sv`] / [`Perl::call_pv`],
//! the `call_sv` of perlcall with the stack handling done and `die`
//! turned into a `Result` (GH-46).

use std::ffi::CString;

use libperl_sys::SV;

use crate::{Perl, Sv, Want};

/// A Perl call ended in `die`: the `Err` of [`Perl::call_sv`] and
/// [`Perl::call_pv`]. Holds a mortal copy of `$@` as it was when the
/// call returned — a string for `die "text"`, a reference for an
/// exception object.
#[derive(Clone, Copy)]
pub struct Died(Sv);

impl Died {
    /// The exception value (a copy of `$@`).
    #[inline]
    pub fn sv(&self) -> Sv {
        self.0
    }

    /// The exception as text: the message of a `die "text"`, and for
    /// an exception object whatever it stringifies to (which runs its
    /// overloaded `""`, if it has one).
    pub fn message(&self, perl: &Perl) -> String {
        String::from_utf8_lossy(self.0.pv(perl)).into_owned()
    }
}

impl std::fmt::Debug for Died {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // No interpreter here, so only a plain string can be shown.
        let sv = self.0.as_ptr();
        unsafe {
            if libperl_sys::SvPOK(sv) as u32 != 0 {
                let bytes = std::slice::from_raw_parts(
                    libperl_sys::SvPVX_const(sv) as *const u8,
                    libperl_sys::SvCUR(sv) as usize,
                );
                write!(f, "Died({:?})", String::from_utf8_lossy(bytes))
            } else {
                f.write_str("Died(<exception object>)")
            }
        }
    }
}

impl Perl {
    /// Call the sub `callee` — a code reference, a CV, or the name of
    /// a sub as a string — with `args`, in context `want`, and return
    /// what it returns (`call_sv`).
    ///
    /// The call is always made under `G_EVAL`: a `die` inside it comes
    /// back as `Err` instead of unwinding through the Rust caller, and
    /// `$@` is left as an `eval` would leave it (set on `Err`, empty
    /// on `Ok`).
    ///
    /// The number of values returned follows `want`: none for
    /// [`Want::Void`] (the sub's values are discarded), exactly one
    /// for [`Want::Scalar`], any number for [`Want::List`].
    ///
    /// Like the `Sv` constructors, everything handed back is mortal:
    /// valid until perl next frees temporaries in the caller's scope
    /// (the end of the calling statement, for an XSUB or a pp hook).
    /// Take a reference on what must live longer.
    ///
    /// ```no_run
    /// # use libperl_rs::*;
    /// # let perl = Perl::new();
    /// let args = [Sv::new_iv(&perl, 3), Sv::new_iv(&perl, 4)];
    /// match perl.call_pv("main::add", &args, Want::Scalar) {
    ///     Ok(ret) => println!("{}", ret[0].iv(&perl)),
    ///     Err(e) => eprintln!("add died: {}", e.message(&perl)),
    /// }
    /// ```
    ///
    /// This runs Perl code, so it may be called wherever perl itself
    /// could call a sub: from an XSUB, from a pp hook (the stacks are
    /// left as they were found), or by an embedder once `parse` has
    /// returned. Inside a hook, remember that the hook is entered
    /// again for the ops of the code being called.
    pub fn call_sv(&self, callee: Sv, args: &[Sv], want: Want) -> Result<Vec<Sv>, Died> {
        let mut flags = want as u32 | libperl_sys::G_EVAL;
        if want == Want::Void {
            flags |= libperl_sys::G_DISCARD;
        }
        unsafe {
            // `call_sv` saves `PL_op` on the save stack and counts on
            // the caller's scope to bring it back.
            crate::thx_call!(self, Perl_push_scope,);
            self.push_mark();
            self.push_args(args);
            let n = crate::thx_call!(self, Perl_call_sv, callee.as_ptr(), flags as _) as isize;
            let ret = self.pop_results(n.max(0) as usize);
            crate::thx_call!(self, Perl_pop_scope,);

            match self.take_error() {
                Some(died) => Err(died),
                None => Ok(ret),
            }
        }
    }

    /// Call the sub named `name` (`"main::f"`, `"Some::Package::f"`;
    /// an unqualified name is looked up in `main`). Everything else
    /// is as for [`call_sv`](Perl::call_sv); a sub that does not
    /// exist is an `Err`, as it would be a `die` in Perl.
    ///
    /// Panics if `name` contains a NUL byte.
    pub fn call_pv(&self, name: &str, args: &[Sv], want: Want) -> Result<Vec<Sv>, Died> {
        // Not `Perl_call_pv`: handing the name to `call_sv` is what it
        // does too, minus creating the sub's glob when it is missing.
        let name = CString::new(name).expect("sub name contains a NUL byte");
        let name = unsafe {
            let raw = crate::thx_call!(self, Perl_newSVpv, name.as_ptr(), 0);
            Sv::from_raw_unchecked(crate::thx_call!(self, Perl_sv_2mortal, raw))
        };
        self.call_sv(name, args, want)
    }

    /// `PUSHMARK(PL_stack_sp)`.
    unsafe fn push_mark(&self) {
        let p = self.as_ptr();
        unsafe {
            let markp = libperl_sys::PL_markstack_ptr_ptr!(p);
            *markp = (*markp).add(1);
            if *markp == libperl_sys::PL_markstack_max!(p) {
                // Moves the mark stack and updates PL_markstack_ptr.
                // What it returns differs per perl; re-read instead.
                let _ = crate::thx_call!(self, Perl_markstack_grow,);
            }
            let off = libperl_sys::PL_stack_sp!(p).offset_from(libperl_sys::PL_stack_base!(p));
            **markp = off as _;
        }
    }

    /// `EXTEND` + `PUSHs` for each argument, straight on `PL_stack_sp`
    /// (no local copy, hence no `PUTBACK`).
    unsafe fn push_args(&self, args: &[Sv]) {
        if args.is_empty() {
            return;
        }
        unsafe {
            // 5.40's rpp_* take the reference a counted stack owns.
            #[cfg(perlapi_ver40)]
            {
                crate::thx_call!(self, rpp_extend, args.len() as _);
                for a in args {
                    crate::thx_call!(self, rpp_push_1, a.as_ptr());
                }
            }
            #[cfg(not(perlapi_ver40))]
            {
                let p = self.as_ptr();
                let spp = libperl_sys::PL_stack_sp_ptr!(p);
                let room = libperl_sys::PL_stack_max!(p).offset_from(*spp);
                if room < args.len() as isize {
                    // Sets PL_stack_sp itself (the stack may move).
                    let _ = crate::thx_call!(self, Perl_stack_grow, *spp, *spp, args.len() as _);
                }
                for a in args {
                    *spp = (*spp).add(1);
                    **spp = a.as_ptr();
                }
            }
        }
    }

    /// Take the top `n` values off the stack, in order, each kept
    /// alive by a mortal reference of its own.
    unsafe fn pop_results(&self, n: usize) -> Vec<Sv> {
        if n == 0 {
            return Vec::new();
        }
        let p = self.as_ptr();
        unsafe {
            let spp = libperl_sys::PL_stack_sp_ptr!(p);
            let first: *mut *mut SV = (*spp).sub(n - 1);
            let ret = (0..n)
                .map(|i| {
                    let sv = crate::sv_refcnt_inc(*first.add(i));
                    Sv::from_raw_unchecked(crate::thx_call!(self, Perl_sv_2mortal, sv))
                })
                .collect();
            #[cfg(perlapi_ver40)]
            {
                crate::thx_call!(self, rpp_popfree_to, first.sub(1));
            }
            #[cfg(not(perlapi_ver40))]
            {
                *spp = first.sub(1);
            }
            ret
        }
    }

    /// `$@` as a [`Died`] if it is set, the way `if ($@)` asks.
    unsafe fn take_error(&self) -> Option<Died> {
        unsafe {
            let errgv = libperl_sys::PL_errgv!(self.as_ptr());
            if errgv.is_null() {
                return None;
            }
            let errsv = Sv::from_raw(crate::thx_call!(self, GvSVn, errgv as _))?;
            if !errsv.is_true(self) {
                return None;
            }
            let copy = crate::thx_call!(self, sv_mortalcopy, errsv.as_ptr());
            Sv::from_raw(copy).map(Died)
        }
    }
}
