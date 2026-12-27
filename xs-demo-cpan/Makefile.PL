use strict;
use warnings;
use ExtUtils::MakeMaker;

# The XS part is built by cargo. Without it there is nothing to build:
# leave no Makefile, which CPAN clients and testers read as "this
# platform cannot build the distribution".
my $cargo_version = `cargo --version 2>&1`;
unless ($? == 0) {
    warn "cargo (https://rustup.rs) is required to build this distribution.\n";
    exit 0;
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

# MakeMaker sees no .xs file and plans a pure-perl build. This adds
# the shared object to it: `make` asks builder/cargo-build.pl to build the
# crate and put the result where an XS module's object belongs,
#
#     blib/arch/auto/LibPerlRs/Demo/Hello/Hello.so
#
# From there `make test` and `make install` treat it like any other.
# The rule runs every time (FORCE); cargo decides what is out of date.
sub MY::postamble {
    return <<'MAKE';
RUST_XS = $(INST_ARCHAUTODIR)/$(BASEEXT).$(DLEXT)

pure_all :: $(RUST_XS)

$(RUST_XS) : $(INST_ARCHAUTODIR)$(DFSEP).exists FORCE
	$(FULLPERLRUN) builder/cargo-build.pl $(RUST_XS)
MAKE
}
