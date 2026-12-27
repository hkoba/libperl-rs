package LibPerlRs::Demo::Hello;
use strict;
use warnings;

our $VERSION = '0.01';

require XSLoader;
XSLoader::load(__PACKAGE__, $VERSION);

1;
__END__

=head1 NAME

LibPerlRs::Demo::Hello - template of a module whose XS part is written in Rust

=head1 SYNOPSIS

  use LibPerlRs::Demo::Hello;

  print LibPerlRs::Demo::Hello::hello("world"), "\n";   # Hello, world!
  print LibPerlRs::Demo::Hello::add(2, 3), "\n";        # 5

=head1 DESCRIPTION

The subs are implemented in F<src/lib.rs> with libperl-rs. See
F<README.md> for how the distribution is built.

=cut
