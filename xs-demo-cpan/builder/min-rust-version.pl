#!/usr/bin/env perl
# For the author: print the highest `rust-version` among the packages
# in Cargo.lock, which is the value for $MIN_CARGO_VERSION in
# Makefile.PL. Run it in the distribution's top directory.
use strict;
use warnings;
use JSON::PP qw(decode_json);
use version;

my $cargo = $ENV{CARGO} || 'cargo';
open my $fh, '-|', $cargo, 'metadata', '--format-version', '1', '--locked'
    or die "$0: cannot run $cargo: $!\n";
my $metadata = decode_json(do { local $/; <$fh> });
close $fh or die "$0: cargo metadata failed\n";

my ($max) = sort { version->parse($b) <=> version->parse($a) }
    grep { defined } map { $_->{rust_version} } @{ $metadata->{packages} };
print defined $max ? "$max\n" : "no package declares a rust-version\n";
