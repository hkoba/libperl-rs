# libperl-config

Build-time helper for crates that link against `libperl`. Reads the
local Perl installation's `Config.pm` (via `perl -V:...`) and turns
the answers into `cargo:` directives + `cfg(...)` flags.

Used by [`libperl-sys`][sys] and [`libperl-rs`][rs] build scripts.

## Usage

```rust
// build.rs
use libperl_config::PerlConfig;

fn main() {
    let config = PerlConfig::default();
    config.emit_cargo_ldopts();              // link flags from $Config{ldopts}
    config.emit_features(&["useithreads"]);  // cfg(perl_useithreads) if set
    config.emit_all_perlapi_versions(10);    // cfg(perlapi_ver26)..ver42
}
```

The dependent crate's source can then write things like:

```rust
#[cfg(perl_useithreads)]
fn foo(my_perl: *mut PerlInterpreter) { ... }

#[cfg(not(perl_useithreads))]
fn foo() { ... }
```

## Shared and static libperl

`emit_cargo_ldopts()` looks at `$Config{useshrplib}`.

- **Shared libperl.** `-lperl` and the other libraries of
  `ExtUtils::Embed`'s `ldopts` are linked into every product, and an
  rpath to perl's `CORE` directory is added.
- **Static libperl** (the default of perl-build, perlbrew and plenv).
  What is right depends on the product:
  - an executable (binary, test, example, bench) gets the whole of
    `libperl.a` and exports its symbols, so that XS modules the
    embedded perl loads later can resolve `Perl_*` from it;
  - a cdylib, which is an XS module, gets no libperl. The perl
    executable that loads it holds the interpreter and the symbols
    are resolved from there, as for an XS module written in C.

With a static libperl the link arguments are set per target kind, and
cargo applies those only to the targets of the package whose build
script emits them. So:

- A package that builds an executable must call
  `emit_cargo_ldopts()` in its own `build.rs`. Depending on
  `libperl-sys` is not enough.
- Which targets the package has is read from its `Cargo.toml` and
  from the directories cargo looks in (`src/main.rs`, `src/bin`,
  `tests`, `examples`, `benches`, and `[[bin]]` / `[[test]]` /
  `[[example]]` / `[[bench]]` tables).
- In a package that has a cdylib, the unit tests of the library (`cargo
  test --lib`) get no libperl and cannot call into perl. Tests under
  `tests/` can.
- rustc links position independent executables (PIE). When the
  objects in `libperl.a` are not position independent (perl's C
  compiler does not default to PIE, as on Fedora; Debian's and
  Ubuntu's do), the executable is linked with `-no-pie` instead. This
  is decided by asking perl's C compiler, with perl's `ccflags`,
  whether it defines `__PIC__` or `__PIE__`. An XS module is not
  affected.

## License

`GPL-1.0-or-later OR Artistic-1.0-Perl`. Same terms as Perl 5 itself.

[sys]: https://crates.io/crates/libperl-sys
[rs]: https://crates.io/crates/libperl-rs
