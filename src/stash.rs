//! Stash (package symbol table) traversal — enumerate the subs of a
//! package tree the way `%Foo::` looks in Perl. Step 2's north-star
//! walker (`docs/plan/README.md` §4 Step 2.3), rebuilt from
//! libperl-proto0's `eg/stash_walker0.rs` / examples `105`-`107` on
//! the new newtype layer.
//!
//! ```no_run
//! # use libperl_rs::*;
//! # let mut perl = Perl::new();
//! let mut walker = StashWalker::new(&perl);
//! walker.walk("main", &mut |e| {
//!     println!("{}::{} from {:?}", e.package, e.name, e.cv.file());
//! });
//! ```

use std::collections::HashSet;

use crate::{Cv, Gv, Perl, Phase, SvKind};

/// One named sub found in a stash: `package` is the normalized
/// package path (`"main"`, `"Foo::Bar"`), `name` the symbol name
/// inside it. `gv` is the glob the CV hangs off, or `None` when the
/// stash slot held a bare code reference instead of a full glob (the
/// sub-ref-in-stash optimisation).
pub struct SubEntry {
    pub package: String,
    pub name: String,
    pub cv: Cv,
    pub gv: Option<Gv>,
}

/// Recursive stash walker with cycle protection. Reusable across
/// multiple [`walk`](StashWalker::walk) calls — the seen-set persists,
/// so each package is visited at most once per walker.
pub struct StashWalker<'p> {
    perl: &'p Perl,
    seen: HashSet<String>,
}

impl<'p> StashWalker<'p> {
    pub fn new(perl: &'p Perl) -> Self {
        StashWalker {
            perl,
            seen: HashSet::new(),
        }
    }

    /// Walk the package `pack` (typically `"main"`) and, recursively,
    /// every sub-package reachable from it, calling `emit` for each
    /// named sub. Symbols other than subs (scalars, arrays, ...) are
    /// skipped.
    pub fn walk(&mut self, pack: &str, emit: &mut dyn FnMut(&SubEntry)) {
        self.walk_raw(pack, &mut |package, name, cv, gv| {
            emit(&SubEntry {
                package: package.to_string(),
                name: String::from_utf8_lossy(name).into_owned(),
                cv,
                gv,
            })
        });
    }

    /// Like [`walk`](StashWalker::walk), but hands out only the CV of
    /// each named sub and builds no `String` per sub. For callers
    /// that enumerate every sub of a large program and identify them
    /// by what the CV itself says (file, first COP, ...).
    pub fn walk_cvs(&mut self, pack: &str, emit: &mut dyn FnMut(Cv)) {
        self.walk_raw(pack, &mut |_, _, cv, _| emit(cv));
    }

    fn walk_raw(&mut self, pack: &str, emit: &mut dyn FnMut(&str, &[u8], Cv, Option<Gv>)) {
        if !self.seen.insert(pack.to_string()) {
            return;
        }
        let Some(stash) = self.perl.gv_stashpv(pack, 0) else {
            return;
        };
        for (key, val) in stash.iter(self.perl) {
            match val.kind() {
                // `ref $Foo::{bar} eq 'CODE'` — the slot holds a bare
                // sub ref (constant / stub optimisation), no glob.
                SvKind::Ref(target) => {
                    if let SvKind::Code(cv) = target.kind() {
                        emit(pack, key, cv, None);
                    }
                }
                SvKind::Glob(gv) => {
                    if let Some(cv) = gv.cv() {
                        emit(pack, key, cv, Some(gv));
                    }
                    // A trailing-`::` glob is a sub-package: recurse.
                    if let Some(base) = key.strip_suffix(b"::") {
                        if !base.is_empty() {
                            let base = String::from_utf8_lossy(base);
                            let child = if pack == "main" {
                                base.into_owned()
                            } else {
                                format!("{pack}::{base}")
                            };
                            self.walk_raw(&child, emit);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// How a [`CvWalker`] came across a CV.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CvOrigin {
    /// The main program ([`Perl::main_cv`]). Its op tree is
    /// [`Perl::main_root`], not the CV's own root.
    Main,
    /// A phase block ([`Perl::special_blocks`]).
    Phase(Phase),
    /// A named sub found in a stash.
    Named,
    /// Found in the pad of another CV: an anonymous sub or a
    /// `my sub`.
    Inner,
}

/// Enumerates every Perl-level CV the interpreter currently holds:
/// the main program, the phase blocks, every named sub, and — through
/// the pads of all of those, recursively — the anonymous subs and
/// `my sub`s nested in them. XSUBs and bodiless stubs are left out.
///
/// This is the set a coverage tool or an optree analyser has to look
/// at; [`StashWalker`] alone stops at named subs.
///
/// Each CV is reported once (the seen-set is keyed by CV address and
/// persists across calls). What cannot be found this way is code
/// perl no longer holds or does not hold yet: `BEGIN` blocks that
/// already ran without [`Perl::save_begin_blocks`], the file-level
/// code of a `require`d file once it has returned, and string evals
/// that are not running.
///
/// ```no_run
/// # use libperl_rs::*;
/// # let perl = Perl::new();
/// let mut walker = CvWalker::new(&perl);
/// walker.walk(&mut |cv, origin| {
///     let root = match origin {
///         CvOrigin::Main => perl.main_root(),
///         _ => cv.root_op(),
///     };
///     println!("{origin:?} {:?} has body: {}", cv.file(), root.is_some());
/// });
/// ```
pub struct CvWalker<'p> {
    perl: &'p Perl,
    seen: HashSet<*mut libperl_sys::CV>,
}

impl<'p> CvWalker<'p> {
    pub fn new(perl: &'p Perl) -> Self {
        CvWalker {
            perl,
            seen: HashSet::new(),
        }
    }

    /// Report every CV not reported before.
    pub fn walk(&mut self, emit: &mut dyn FnMut(Cv, CvOrigin)) {
        // Collect the roots first, so that a named sub or a phase
        // block that also sits in some pad keeps its own origin.
        let mut roots: Vec<(Cv, CvOrigin)> = Vec::new();
        if let Some(cv) = self.perl.main_cv() {
            roots.push((cv, CvOrigin::Main));
        }
        for phase in Phase::ALL {
            for cv in self.perl.special_blocks(phase) {
                roots.push((cv, CvOrigin::Phase(phase)));
            }
        }
        StashWalker::new(self.perl).walk_cvs("main", &mut |cv| roots.push((cv, CvOrigin::Named)));

        let mut pending: Vec<Cv> = Vec::new();
        for (cv, origin) in roots {
            self.report(cv, origin, &mut pending, emit);
        }
        while let Some(cv) = pending.pop() {
            self.report(cv, CvOrigin::Inner, &mut pending, emit);
        }
    }

    /// Report `cv` and everything nested in it, unless already
    /// reported. For CVs the walk cannot find by itself — e.g. one a
    /// hook saw running.
    pub fn visit(&mut self, cv: Cv, origin: CvOrigin, emit: &mut dyn FnMut(Cv, CvOrigin)) {
        let mut pending: Vec<Cv> = Vec::new();
        self.report(cv, origin, &mut pending, emit);
        while let Some(cv) = pending.pop() {
            self.report(cv, CvOrigin::Inner, &mut pending, emit);
        }
    }

    fn report(
        &mut self,
        cv: Cv,
        origin: CvOrigin,
        pending: &mut Vec<Cv>,
        emit: &mut dyn FnMut(Cv, CvOrigin),
    ) {
        if cv.is_xsub() || !self.seen.insert(cv.as_ptr()) {
            return;
        }
        // The main CV keeps its op tree in PL_main_root; every other
        // CV without a root is a stub (`sub foo;`) with nothing to
        // look at and an empty pad.
        if origin == CvOrigin::Main || !cv.root().is_null() {
            emit(cv, origin);
        }
        pending.extend(cv.inner_cvs());
    }
}
