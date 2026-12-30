# libperl-rs

Embed the Perl 5 runtime inside a Rust application. A safe-ish wrapper
on top of [`libperl-sys`](https://crates.io/crates/libperl-sys) (the
raw FFI layer) and [`libperl-macros`](https://crates.io/crates/libperl-macros)
(`#[xs_sub]` / `xs_boot!` for writing XS modules in pure Rust).

## Workspace layout

| Crate | Role |
|---|---|
| [`libperl-rs`](./)                   | High-level Rust API. Start here. |
| [`libperl-sys`](./libperl-sys)       | Low-level FFI bindings (bindgen + libperl-macrogen). |
| [`libperl-macros`](./libperl-macros) | Proc-macros (`#[thx]`, `#[xs_sub]`, `xs_boot!`) for writing XS subs in Rust. |
| [`libperl-config`](./libperl-config) | Build-script helper that reads `Config.pm`. |
| `xs-demo-mytest` / `xs-demo-mytest2` | End-to-end demo XS modules used by the test suite. |
| [`xs-demo-cpan`](./xs-demo-cpan) | Template of a CPAN distribution with a Rust XS part: `Makefile.PL` drives cargo, so it installs with cpanm / cpm. Not a workspace member. |

The auto-generated raw bindings (the C macros and `static inline`
functions that `bindgen` skips) come from a separate companion crate,
[`libperl-macrogen`](https://crates.io/crates/libperl-macrogen).

## Status

Pre-1.0. Breaking changes are allowed at minor version bumps
(`0.4 → 0.5 → ...`) per the Rust ecosystem convention for `0.x`
crates. The 0.4.0 line corresponds to the rebuild plan tracked in
`docs/plan/README.md` (Phase 3.10 = perlxstut EXAMPLE 1–6
coverage). CI exercises Perl 5.30 / 5.32 / 5.34 / 5.36 / 5.38 /
5.40 / 5.42 / latest, both threaded and non-threaded.

## Build requirements

- Perl 5 with development headers (`perl-dev` / `perl-devel`).
- LLVM + libclang (for `bindgen`).
- Internet access at first build (libperl-macrogen downloads a
  pre-extracted apidoc snapshot from GitHub Releases — see that
  crate's README).

### Shared or static libperl

Both work, and which one a perl has is detected (`useshrplib`).

With a perl whose libperl is static (the default of perl-build,
perlbrew and plenv), a package that builds an executable (a binary, a
test, an example) has to call
`libperl_config::PerlConfig::emit_cargo_ldopts()` from its own
`build.rs`. The link arguments differ per product: an executable takes
the whole of `libperl.a` and exports its symbols, an XS module (a
cdylib) takes no libperl at all. Cargo lets a build script set such
arguments only for the targets of its own package. See the
[libperl-config README](./libperl-config/README.md).

## Quick test

```bash
cargo test --all --examples
```

For a multi-version sweep without polluting your local toolchain:

```bash
./runtest-docker.zsh --image=perl:5.40           # non-threaded
./runtest-docker.zsh --image=perl:5.40-threaded  # threaded
```

## License

Dual-licensed under the same terms as Perl 5 itself:
`GPL-1.0-or-later OR Artistic-1.0-Perl`.
