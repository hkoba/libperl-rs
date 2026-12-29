use strict;
use warnings;
use Config;
use ExtUtils::MakeMaker;

# The oldest cargo that builds the crate: the highest `rust-version`
# among the packages in Cargo.lock. README.md shows how to compute it.
my $MIN_CARGO_VERSION = '1.88';

# The XS part is built by cargo. Where that cannot work there is
# nothing to build: leave no Makefile and exit with status 0, as
# check_lib_or_exit of Devel::CheckLib does. CPAN clients see no
# Makefile and report a failed configure; CPAN testers do not send a
# FAIL report, which a die here could provoke.
sub cannot_build {
    warn @_, "\n", "No Makefile written.\n";
    exit 0;
}

my $cargo = $ENV{CARGO} || 'cargo';

my $cargo_version = `$cargo --version 2>&1`;
unless ($? == 0) {
    cannot_build("cargo (https://rustup.rs) is required to build this distribution.");
}
if (my @have = $cargo_version =~ /^cargo (\d+)\.(\d+)/) {
    my @want = split /\./, $MIN_CARGO_VERSION;
    if (($have[0] <=> $want[0] || $have[1] <=> $want[1]) < 0) {
        cannot_build("cargo $MIN_CARGO_VERSION or later is required; ",
                     "this is cargo $have[0].$have[1].");
    }
}

# libperl-sys runs bindgen over perl.h.
my $perl_h = "$Config{archlibexp}/CORE/perl.h";
unless (-f $perl_h) {
    cannot_build("The perl headers are required ($perl_h not found); ",
                 "install perl's development package.");
}

# The two checks below are guesses about what the build will find. Set
# RUST_XS_SKIP_CHECKS=1 to go on when one of them is wrong.
unless ($ENV{RUST_XS_SKIP_CHECKS}) {
    my $skip = "(Set RUST_XS_SKIP_CHECKS=1 to try anyway.)";

    # With a static libperl.a that was not compiled as position
    # independent code, linking the shared object fails ("recompile
    # with -fPIC").
    unless (($Config{useshrplib} // '') eq 'true') {
        cannot_build("This perl has no shared libperl (useshrplib is not 'true'); ",
                     "the Rust XS part cannot be linked against it.\n$skip");
    }

    unless (find_libclang()) {
        cannot_build("libclang is required (bindgen uses it) and was not found; ",
                     "install it or set LIBCLANG_PATH.\n$skip");
    }
}

# Looks where bindgen (clang-sys) looks.
sub find_libclang {
    my @dirs;
    if (defined(my $path = $ENV{LIBCLANG_PATH})) {
        return 1 if -f $path;
        push @dirs, $path;
    }
    for my $llvm_config (grep { defined } $ENV{LLVM_CONFIG_PATH}, 'llvm-config') {
        my $dir = `$llvm_config --libdir 2>&1`;
        next unless $? == 0;
        chomp $dir;
        push @dirs, $dir;
    }
    if ($^O eq 'linux') {
        my $cache = `ldconfig -p 2>&1`;
        return 1 if $? == 0 and $cache =~ /\blibclang(?:-[\d.]+)?\.so/;
    }
    push @dirs, grep { defined and length } split /:/, $ENV{LD_LIBRARY_PATH} // '';
    push @dirs, map { glob $_ } qw(
        /usr/lib /usr/lib64 /usr/local/lib /usr/local/lib64
        /usr/lib/*-linux-gnu*
        /usr/lib/llvm*/lib /usr/lib64/llvm*/lib /usr/lib/llvm/*/lib*
        /usr/local/llvm*/lib /usr/local/opt/llvm*/lib /opt/homebrew/opt/llvm*/lib
        /Library/Developer/CommandLineTools/usr/lib
        /Applications/Xcode.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr/lib
    );
    for my $dir (@dirs) {
        opendir my $dh, $dir or next;
        return 1 if grep { /^libclang(?:-[\d.]+)?\.(?:so|dylib|dll)\b/ } readdir $dh;
    }
    return 0;
}

WriteMakefile(
    NAME             => 'LibPerlRs::Demo::Hello',
    VERSION_FROM     => 'lib/LibPerlRs/Demo/Hello.pm',
    ABSTRACT_FROM    => 'lib/LibPerlRs/Demo/Hello.pm',
    LICENSE          => 'perl_5',
    MIN_PERL_VERSION => '5.020',
    CONFIGURE_REQUIRES => { 'ExtUtils::MakeMaker' => '6.64' },
    TEST_REQUIRES      => { 'Test::More' => '0.88' },
    realclean          => { FILES => 'target' },
);

# The overrides are in package MY, not written as `sub MY::install`,
# because SUPER:: is resolved against the package a sub is compiled in.
package MY;

# MakeMaker sees no .xs file and plans a pure-perl build. This adds
# the shared object to it: `make` asks builder/cargo-build.pl to build the
# crate and put the result where an XS module's object belongs,
#
#     blib/arch/auto/LibPerlRs/Demo/Hello/Hello.so
#
# From there `make test` and `make install` treat it like any other.
# The rule runs every time (FORCE); cargo decides what is out of date.
#
# CARGO_LOCKED makes a Cargo.lock that does not satisfy Cargo.toml an
# error, so that an install builds exactly the versions in the shipped
# lock file. To update dependencies, run `make CARGO_LOCKED=`.
sub postamble {
    my $self = shift;
    # Written with no `$`, which make and the shell would both expand.
    my $blib_ready = $self->oneliner(<<'PERL');
exit 0 if -f shift and -f shift;
print STDERR qq{*** Nothing built to install. Run "make" (and "make test") first.\n};
exit 1;
PERL
    return <<'MAKE' . "\t\$(NOECHO) $blib_ready \$(RUST_XS) pm_to_blib\n";
RUST_XS = $(INST_ARCHAUTODIR)/$(BASEEXT).$(DLEXT)
CARGO_LOCKED = --locked

pure_all :: $(RUST_XS)

$(RUST_XS) : $(INST_ARCHAUTODIR)$(DFSEP).exists FORCE
	$(FULLPERLRUN) builder/cargo-build.pl $(RUST_XS) $(CARGO_LOCKED)

.PHONY: blib_ready

blib_ready ::
MAKE
}

# MakeMaker makes every install target depend on `all`, and `all` runs
# the FORCEd rule above. `make install` would then call cargo again:
# as root under `sudo make install`, with root's CARGO_HOME (so
# everything is fetched and compiled from nothing) and leaving files
# owned by root under target/. The install targets get a check that
# `make` was run in place of `all`.
sub install {
    my $self = shift;
    my $section = $self->SUPER::install(@_);
    my $pure = $section =~ s/^(pure_(?:perl|site|vendor)_install ::) all\b/$1 blib_ready/mg;
    my $doc  = $section =~ s/^(doc_(?:perl|site|vendor)_install ::) all\b/$1/mg;
    unless ($pure == 3 and $doc == 3) {
        warn "The install targets of this ExtUtils::MakeMaker are not as expected; ",
            "\"make install\" may run cargo again.\n";
    }
    return $section;
}
