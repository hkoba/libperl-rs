# xs-demo-cpan — a CPAN distribution whose XS part is written in Rust

A template for shipping a libperl-rs XS module so that it installs
with the usual CPAN clients:

```sh
cpanm LibPerlRs-Demo-Hello-0.01.tar.gz
cpm install LibPerlRs-Demo-Hello-0.01.tar.gz
```

or by hand:

```sh
perl Makefile.PL
make
make test
make install        # or: sudo make install
```

`make install` only copies what `make` built. It does not run cargo,
so `sudo make install` compiles nothing as root. Without a `make`
before it, it stops with a message.

The person installing needs `cargo` and what `libperl-sys` needs to
build (libclang, the perl headers, a shared libperl) in addition to
perl and `make`. `Makefile.PL` checks for these.

## How it works

cargo builds the crate as `lib<crate>.so` somewhere under its target
directory. Perl loads an XS module from
`auto/<Package/Path>/<Last>.<dlext>` in `@INC`, so for this module
from `auto/LibPerlRs/Demo/Hello/Hello.so`. The recipe bridges the two
inside an ordinary ExtUtils::MakeMaker build:

| File | Role |
|---|---|
| `Makefile.PL` | Checks that the build can work, then an ordinary pure-perl `WriteMakefile`, plus a `postamble` rule that makes `blib/arch/auto/LibPerlRs/Demo/Hello/Hello.so` part of `make`, and an `install` override that keeps cargo out of `make install`. |
| `builder/cargo-build.pl` | Runs `cargo build --release` with the options the Makefile gives it (`--locked`), asks cargo where the shared library went, and copies it to the path the rule names. |
| `builder/min-rust-version.pl` | For the author: prints the value for `$MIN_CARGO_VERSION`. Not used by the build. |
| `Cargo.toml`, `build.rs`, `src/lib.rs` | The crate. `crate-type = ["cdylib"]`; `xs_boot!` names the package. |
| `lib/LibPerlRs/Demo/Hello.pm` | Calls `XSLoader::load`. |

Once the shared object is in `blib/arch`, the rest is MakeMaker's
normal behaviour: `make test` runs with `blib/arch` in `@INC`, and
`make install` copies it to the architecture-specific library
directory. That is what cpanm and cpm drive, so neither needs to know
about cargo.

## Points that matter

- **Which perl.** The crate must be built against the perl that will
  load it. `builder/cargo-build.pl` sets `PERL` to the perl running
  it, which is the one that ran `Makefile.PL`; `libperl-config` and
  `libperl-sys` read that variable. Nothing depends on which `perl`
  is first in `PATH`.
- **Where cargo put the library.** The script does not guess
  `target/release/lib<name>.so`. It reads cargo's
  `--message-format=json` output, so `CARGO_TARGET_DIR`, cargo
  configuration and the platform's file name are all handled.
- **Keep the helper out of the top directory.** MakeMaker installs
  `*.pl` and `*.pm` files it finds next to `Makefile.PL` as if they
  were modules. That is why the script lives in `builder/`.
- **`[workspace]` in `Cargo.toml`.** The empty table makes the
  distribution its own workspace, so cargo does not go looking for one
  above the directory where a client unpacks the tarball.
- **Cannot build, no Makefile.** `Makefile.PL` exits without writing a
  Makefile when the build cannot work: `cargo` is missing or older
  than `$MIN_CARGO_VERSION`, `perl.h` is not installed, perl has no
  shared libperl (`useshrplib`; with a static `libperl.a` that is not
  position independent the link fails with "recompile with -fPIC"), or
  libclang is not found. It exits with status 0, as
  `check_lib_or_exit` of Devel::CheckLib does: CPAN clients see no
  Makefile and report a failed configure, and CPAN testers do not
  send a FAIL report, which a `die` could provoke. The last two
  checks are guesses; `RUST_XS_SKIP_CHECKS=1` skips them.
- **Which cargo.** `Makefile.PL` and `builder/cargo-build.pl` run the
  program named by the `CARGO` environment variable, or `cargo`. Set
  it for both `perl Makefile.PL` and `make`.
- **Ship `Cargo.lock`.** It is listed in `MANIFEST`, and `make` passes
  `--locked` to cargo, so every install builds the dependency versions
  the author tested: a lock file that does not satisfy `Cargo.toml` is
  an error instead of being rewritten. To update dependencies, run
  `make CARGO_LOCKED=` (or `cargo update`) and ship the new lock file.
- **The rule always runs.** `make` calls cargo every time and lets
  cargo decide what is out of date. The script leaves an unchanged
  `.so` alone.
- **`make install` does not build.** MakeMaker makes its install
  targets depend on `all`, which would run that rule again: under
  `sudo make install`, as root, with root's `CARGO_HOME` (so
  everything is fetched and compiled from nothing) and leaving files
  owned by root under `target/`. `MY::install` in `Makefile.PL`
  replaces that dependency with a check that `make` was run. cpanm,
  cpm and cpan always run `make` first.
- **Measure start-up on the installed layout, not on `blib`.** With
  `-Mblib` or `-Iblib/lib -Iblib/arch` — which is how `make test`
  runs — the `.pm` and the shared object are in different `@INC`
  directories. `XSLoader::load` looks for the object only next to the
  `.pm`, does not find it, and falls back to `DynaLoader`, which
  loads `DynaLoader.pm`, `Config.pm` and more: several milliseconds
  that an installed module never pays (about 6 ms on the machine this
  was measured on, against 1.7 ms for loading the installed module).
  Everything works either way; only timings taken under `blib`
  mislead.

## Adapting it

1. Replace `LibPerlRs::Demo::Hello` and its path forms in
   `Makefile.PL` (`NAME`, `VERSION_FROM`, `ABSTRACT_FROM`), in
   `xs_boot!` in `src/lib.rs`, and in the `.pm` file's name and
   `package` line. The postamble rule needs no change: MakeMaker
   derives `$(INST_ARCHAUTODIR)` and `$(BASEEXT)` from `NAME`.
2. Rename the crate in `Cargo.toml`. Its name is free; the copy step
   gives the file the name perl expects.
3. Update `MANIFEST`.
4. Set `$MIN_CARGO_VERSION` in `Makefile.PL` to the highest
   `rust-version` among the packages in `Cargo.lock`, and again
   whenever the lock file changes. `builder/min-rust-version.pl`
   prints it.
5. `perl Makefile.PL && make dist` to produce the tarball.

## What was checked

On Linux x86_64, with the tarball from `make dist`:

- cpanm 1.7046 and cpm 0.997010 with perl 5.42 (threaded): both
  install `Hello.pm` and `auto/LibPerlRs/Demo/Hello/Hello.so` under
  the architecture directory, and the module loads from there.
- cpanm with perl 5.30 (non-threaded) in a container, with
  `CARGO_TARGET_DIR` pointing outside the distribution.
- `make install DESTDIR=...` after `make`, with perl 5.42 and
  ExtUtils::MakeMaker 7.76: the files are installed and cargo is not
  run. The rewritten install targets were also checked in the Makefile
  that ExtUtils::MakeMaker 6.98 (perl 5.20) writes. CI repeats the
  build and install for every perl in its matrix.

Not checked: macOS and Windows. There the library cargo produces has
a different name (`.dylib`, `.dll`), which the script accepts, but
linking and loading were not tried.

This directory is not a member of the repository's cargo workspace,
and it depends on the published crates, as a real distribution would.
