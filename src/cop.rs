//! `Cop` newtype — a non-null handle to a Perl `COP` ("control op":
//! the `nextstate` / `dbstate` statement-boundary ops that carry
//! source location). This is the source↔OP mapping piece of Step 2 —
//! `CopFILE` / `CopLINE` extraction per `docs/plan/README.md` §4
//! Step 3.3, promoted into the newtype layer.
//!
//! Obtain one via [`Op::as_cop`](crate::Op::as_cop) (class-checked) or
//! [`Cv::first_cop`](crate::Cv::first_cop).

use std::ffi::CStr;
use std::os::raw::c_char;
use std::ptr::NonNull;

use libperl_sys::COP;

use crate::Perl;

/// Non-null pointer to a Perl `COP`. Same ABI as `*mut COP`.
/// Non-owning, like the other newtypes.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct Cop(NonNull<COP>);

impl Cop {
    /// Wrap a raw COP pointer without checking for null.
    ///
    /// # Safety
    /// Caller must guarantee `p` is non-null and points to a valid
    /// COP for at least the lifetime of the resulting `Cop`. Prefer
    /// [`Op::as_cop`](crate::Op::as_cop), which class-checks first.
    #[inline]
    pub unsafe fn from_raw_unchecked(p: *const COP) -> Self {
        debug_assert!(!p.is_null(), "Cop::from_raw_unchecked received a null pointer");
        Cop(unsafe { NonNull::new_unchecked(p as *mut COP) })
    }

    /// Wrap a raw COP pointer, returning `None` on null input.
    #[inline]
    pub fn from_raw(p: *const COP) -> Option<Self> {
        NonNull::new(p as *mut COP).map(Cop)
    }

    /// Raw pointer for FFI calls.
    #[inline]
    pub fn as_ptr(&self) -> *mut COP {
        self.0.as_ptr()
    }

    /// Source line of the statement this COP opens (`CopLINE`).
    #[inline]
    pub fn line(&self) -> u32 {
        unsafe { libperl_sys::CopLINE(self.0.as_ptr()) }
    }

    /// Source file of the statement as the raw `CopFILE` pointer
    /// (null when the COP carries no file).
    ///
    /// This is the form a per-statement hook wants: "same file as the
    /// previous statement" can usually be answered by comparing
    /// pointers, without reading the bytes. Equal pointers always
    /// mean the same file. Whether the statements of one file *have*
    /// equal pointers depends on the perl:
    ///
    /// - non-threaded perls, and threaded perls from 5.38 on, share
    ///   one buffer between the COPs of a compilation unit;
    /// - threaded perls before 5.38 give every COP its own copy.
    ///
    /// So treat a pointer mismatch as "unknown" and compare the bytes
    /// ([`file_cstr`](Cop::file_cstr)) before concluding the file
    /// changed.
    #[inline]
    pub fn file_ptr(&self) -> *const c_char {
        unsafe { libperl_sys::CopFILE(self.0.as_ptr()) as *const c_char }
    }

    /// Source file of the statement, borrowed (no allocation, no
    /// UTF-8 validation). The bytes belong to the COP: they stay
    /// valid as long as the op does.
    #[inline]
    pub fn file_cstr(&self) -> Option<&CStr> {
        let p = self.file_ptr();
        if p.is_null() {
            None
        } else {
            Some(unsafe { CStr::from_ptr(p) })
        }
    }

    /// The stash of the package the statement was compiled in
    /// (`CopSTASH`). `None` when the COP has no stash.
    #[inline]
    pub fn stash(&self, perl: &Perl) -> Option<crate::Hv> {
        let hv = unsafe { libperl_sys::thx::CopSTASH(perl.as_ptr(), self.0.as_ptr()) };
        if hv.is_null() {
            None
        } else {
            Some(unsafe { crate::Hv::from_raw_unchecked(hv) })
        }
    }

    /// Name of the package the statement was compiled in
    /// (`CopSTASHPV`), borrowed. `None` when the COP has no stash.
    ///
    /// Goes through [`stash`](Cop::stash) + `HvNAME` rather than the
    /// `CopSTASHPV` macro, which is not generated on every supported
    /// perl (missing on threaded 5.30).
    #[inline]
    pub fn stash_name_cstr(&self, perl: &Perl) -> Option<&CStr> {
        let hv = self.stash(perl)?;
        let p = unsafe { libperl_sys::HvNAME(hv.as_ptr()) };
        if p.is_null() {
            None
        } else {
            Some(unsafe { CStr::from_ptr(p) })
        }
    }

    /// Source file of the statement (`CopFILE`); `"-e"` for one-liner
    /// scripts, `"(eval N)"` inside string evals. Allocates — see
    /// [`file_cstr`](Cop::file_cstr) / [`file_ptr`](Cop::file_ptr)
    /// for the borrowed forms.
    pub fn file(&self) -> Option<String> {
        let p = unsafe { libperl_sys::CopFILE(self.0.as_ptr()) };
        if p.is_null() {
            None
        } else {
            Some(
                unsafe { std::ffi::CStr::from_ptr(p) }
                    .to_string_lossy()
                    .into_owned(),
            )
        }
    }
}
