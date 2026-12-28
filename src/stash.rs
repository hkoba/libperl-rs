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

/// One CV found by [`CvWalker::walk_tree`], with where it was found.
#[derive(Clone, Copy)]
pub struct CvNode {
    pub cv: Cv,
    pub origin: CvOrigin,
    /// The CV whose pad this one was found in. `None` for the CVs
    /// the walk starts from (`origin` other than
    /// [`CvOrigin::Inner`]).
    ///
    /// This is where the CV is *held*. For the prototype of a nested
    /// sub that is also its lexical parent ([`Cv::outside`]).
    pub parent: Option<Cv>,
    /// Nesting level: 0 for the CVs the walk starts from, 1 for the
    /// CVs in their pads, and so on.
    pub depth: usize,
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
/// persists across calls). One kind of CV is left out on purpose: the
/// prototype of a closure that was installed under a name, which the
/// named sub stands for (see [`walk_tree`](CvWalker::walk_tree)). Closures made from one `sub {...}` are
/// separate CVs sharing one op tree, so "once per CV" is not "once
/// per piece of code": a caller that keys its data by op should
/// also skip roots it has already seen ([`Cv::root_op`]).
///
/// # Order
///
/// [`walk`](CvWalker::walk) and [`walk_tree`](CvWalker::walk_tree)
/// report the main program first, then the phase blocks (phases in
/// [`Phase::ALL`] order, blocks in perl's own order), then the named
/// subs. Each of these is followed at once by the CVs nested in it,
/// depth first, in pad order — which is the order they appear in the
/// source.
///
/// Everything in that order is the same from one run of a program to
/// the next **except the order of the named subs among themselves**:
/// they come out in stash order, and perl randomises its hashes per
/// process. A tool that needs stable positions (a coverage database,
/// say) should collect the [`CvNode`]s and sort the named subs — with
/// their nested CVs, which [`CvNode::depth`] delimits — by something
/// of its own, such as file, line and name. Or sort the starting
/// points beforehand: [`default_roots`](CvWalker::default_roots) and
/// [`walk_tree_from`](CvWalker::walk_tree_from).
///
/// # What is not found
///
/// What cannot be found this way is code
/// perl no longer holds or does not hold yet: `BEGIN` blocks that
/// already ran without [`Perl::save_begin_blocks`], the file-level
/// code of a `require`d file once it has returned, and string evals
/// that are not running.
///
/// A caller that kept such a CV alive itself ([`Cv::refcnt_inc`]) can
/// add it to the starting points with
/// [`walk_tree_from`](CvWalker::walk_tree_from).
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
///
/// With [`walk_tree`](CvWalker::walk_tree) the callback also learns
/// where a nested CV sits:
///
/// ```no_run
/// # use libperl_rs::*;
/// # let perl = Perl::new();
/// let mut walker = CvWalker::new(&perl);
/// walker.walk_tree(&mut |node| {
///     // An anonymous sub written directly in a named sub or in
///     // the main program, as opposed to one nested deeper.
///     let direct = node.depth == 1 && node.cv.is_anon();
///     println!("{:width$}{:?} {direct}", "", node.origin, width = node.depth * 2);
/// });
/// ```
pub struct CvWalker<'p> {
    perl: &'p Perl,
    seen: HashSet<*mut libperl_sys::CV>,
}

/// What a descent from one starting point must leave to the others.
#[derive(Default)]
struct Reserved {
    /// The starting points themselves.
    cvs: HashSet<*mut libperl_sys::CV>,
    /// Their op trees (`CvROOT`), which closure prototypes share.
    op_trees: HashSet<*const libperl_sys::OP>,
}

impl Reserved {
    /// Whether `inner`, found in a pad while descending from the
    /// starting point whose op tree is `own_tree`, belongs to another
    /// starting point.
    fn holds(&self, inner: &Cv, own_tree: *const libperl_sys::OP) -> bool {
        if self.cvs.contains(&inner.as_ptr()) {
            return true;
        }
        // Null (an XSUB, a stub) is never in the set.
        let tree = inner.root();
        tree != own_tree && self.op_trees.contains(&tree)
    }
}

impl<'p> CvWalker<'p> {
    pub fn new(perl: &'p Perl) -> Self {
        CvWalker {
            perl,
            seen: HashSet::new(),
        }
    }

    /// Report every CV not reported before. See the type's docs for
    /// the order.
    pub fn walk(&mut self, emit: &mut dyn FnMut(Cv, CvOrigin)) {
        self.walk_tree(&mut |node| emit(node.cv, node.origin));
    }

    /// Like [`walk`](CvWalker::walk), but each CV comes with the CV
    /// it was found in and its nesting level ([`CvNode`]).
    ///
    /// A CV that is both a starting point and in some pad — a named
    /// sub installed with `*foo = sub {...}`, for one — is reported
    /// as the starting point, at depth 0 and without a parent.
    ///
    /// The same goes for a closure installed under a name
    /// (`*foo = sub { ... $lexical ... }`). There the stash holds a
    /// clone and the pad of the surrounding code holds the prototype
    /// it was cloned from — two CVs on one op tree. The clone is
    /// reported as the starting point, with the subs nested in it
    /// below it; the prototype is left out, so that the code shows up
    /// once and under its name.
    pub fn walk_tree(&mut self, emit: &mut dyn FnMut(&CvNode)) {
        let roots = self.default_roots();
        self.walk_tree_from(&roots, emit);
    }

    /// The starting points [`walk`](CvWalker::walk) and
    /// [`walk_tree`](CvWalker::walk_tree) use, in their order: the
    /// main program, the phase blocks perl still holds, the named
    /// subs (see the type\x27s docs).
    ///
    /// Meant to be extended, filtered or sorted and then handed to
    /// [`walk_tree_from`](CvWalker::walk_tree_from). CVs the walker
    /// has reported already are still listed; walking skips them.
    pub fn default_roots(&self) -> Vec<(Cv, CvOrigin)> {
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
        roots
    }

    /// [`walk_tree`](CvWalker::walk_tree) from starting points of the
    /// caller\x27s choosing, in the order given.
    ///
    /// For a tool that holds CVs perl has let go of — `INIT` blocks
    /// that already ran, a sub that was redefined later — or that
    /// wants the starting points in an order of its own:
    ///
    /// ```no_run
    /// # use libperl_rs::*;
    /// # let perl = Perl::new();
    /// # let kept_inits: Vec<Cv> = Vec::new();
    /// let mut walker = CvWalker::new(&perl);
    /// let mut roots = walker.default_roots();
    /// roots.extend(kept_inits.iter().map(|&cv| (cv, CvOrigin::Phase(Phase::Init))));
    /// // Stable order: the stash order of the named subs is not.
    /// roots.sort_by_cached_key(|(cv, _)| (cv.file(), cv.first_cop(&perl).map(|cop| cop.line())));
    /// walker.walk_tree_from(&roots, &mut |node| {
    ///     println!("{:?} at depth {}", node.origin, node.depth);
    /// });
    /// ```
    ///
    /// The starting points give way to one another as in
    /// [`walk_tree`](CvWalker::walk_tree): one that also sits in the
    /// pad of another, and the closure prototype one was cloned from,
    /// are not reported below the other. That is what sets this apart
    /// from calling [`visit_tree`](CvWalker::visit_tree) once per CV,
    /// where each call knows nothing of the other starting points.
    ///
    /// Each starting point is reported at depth 0 with the origin
    /// given for it. A CV listed twice, or reported by an earlier
    /// call, is skipped. Two starting points that share an op tree
    /// (two closures made from one `sub {...}`, both kept) are
    /// different CVs and are both reported; the subs nested in that
    /// code have one prototype each, which comes below the first of
    /// the two. Telling "same code" apart is the caller\x27s business
    /// ([`Cv::root_op`]).
    pub fn walk_tree_from(&mut self, roots: &[(Cv, CvOrigin)], emit: &mut dyn FnMut(&CvNode)) {
        // Keep the descent into one root from claiming another root
        // that happens to sit in its pad — or the closure prototype
        // another root was cloned from, which shares its op tree.
        let reserved = Reserved {
            cvs: roots.iter().map(|(cv, _)| cv.as_ptr()).collect(),
            op_trees: roots
                .iter()
                .map(|(cv, _)| cv.root())
                .filter(|root| !root.is_null())
                .collect(),
        };
        for &(cv, origin) in roots {
            self.descend(cv, origin, &reserved, emit);
        }
    }

    /// Report `cv` and everything nested in it, unless already
    /// reported. For CVs the walk cannot find by itself — e.g. one a
    /// hook saw running.
    pub fn visit(&mut self, cv: Cv, origin: CvOrigin, emit: &mut dyn FnMut(Cv, CvOrigin)) {
        self.visit_tree(cv, origin, &mut |node| emit(node.cv, node.origin));
    }

    /// [`visit`](CvWalker::visit) with the parent and nesting level of
    /// each CV, as in [`walk_tree`](CvWalker::walk_tree). `cv` itself
    /// is reported at depth 0.
    ///
    /// The descent knows of no other starting point, so it reports
    /// whatever sits in the pads below `cv` — including a named sub
    /// or a closure prototype that [`walk_tree`](CvWalker::walk_tree)
    /// would have left to its name. To walk several CVs of your own
    /// with that rule applied, use
    /// [`walk_tree_from`](CvWalker::walk_tree_from).
    pub fn visit_tree(&mut self, cv: Cv, origin: CvOrigin, emit: &mut dyn FnMut(&CvNode)) {
        self.descend(cv, origin, &Reserved::default(), emit);
    }

    /// Depth-first, parents before children, children in pad order.
    fn descend(
        &mut self,
        cv: Cv,
        origin: CvOrigin,
        reserved: &Reserved,
        emit: &mut dyn FnMut(&CvNode),
    ) {
        // The op tree being descended from: pad CVs sharing it are
        // not another starting point's business.
        let own_tree = cv.root();
        let mut pending = vec![CvNode {
            cv,
            origin,
            parent: None,
            depth: 0,
        }];
        while let Some(node) = pending.pop() {
            let cv = node.cv;
            if cv.is_xsub() || !self.seen.insert(cv.as_ptr()) {
                continue;
            }
            // The main CV keeps its op tree in PL_main_root; every
            // other CV without a root is a stub (`sub foo;`) with
            // nothing to look at and an empty pad.
            if node.origin == CvOrigin::Main || !cv.root().is_null() {
                emit(&node);
            }
            // Reversed, so that the first pad entry is popped first.
            pending.extend(
                cv.inner_cvs()
                    .into_iter()
                    .rev()
                    .filter(|inner| !reserved.holds(inner, own_tree))
                    .map(|inner| CvNode {
                        cv: inner,
                        origin: CvOrigin::Inner,
                        parent: Some(cv),
                        depth: node.depth + 1,
                    }),
            );
        }
    }
}
