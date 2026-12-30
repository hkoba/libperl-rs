//! An embedded interpreter loads an XS module with `dlopen`, and that
//! module resolves `Perl_*` from the process. With a shared libperl
//! the symbols come from `libperl.so`. With a static one they must
//! come from this executable, which needs the whole of `libperl.a`
//! linked in and its symbols exported (GH-53).
//!
//! Single `#[test]`: one interpreter per process.

use libperl_rs::*;

#[test]
fn embedded_perl_loads_an_xs_module() {
    let script = "use POSIX (); our $seen = POSIX::floor(2.5) + POSIX::strtol('ff', 16);";
    let mut perl = Perl::new();
    let rc = perl.parse(&["libperl-rs-test", "-e", script], &[]);
    assert_eq!(rc, 0, "perl_parse failed (could POSIX be loaded?)");
    assert_eq!(perl.run(), 0, "perl_run failed");

    let seen = perl.get_sv("main::seen", 0).expect("$main::seen");
    assert_eq!(seen.pv(&perl), b"257");
}
