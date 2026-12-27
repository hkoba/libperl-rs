use strict;
use warnings;
use Test::More;

use LibPerlRs::Demo::Hello;

is(LibPerlRs::Demo::Hello::hello("world"), "Hello, world!", 'hello');
is(LibPerlRs::Demo::Hello::add(2, 3), 5, 'add');

# The shared object was found under auto/, where XSLoader looks.
my ($so) = grep { m{auto/LibPerlRs/Demo/Hello/Hello\.\w+$} } @DynaLoader::dl_shared_objects;
ok($so, 'loaded from auto/LibPerlRs/Demo/Hello/') or diag "@DynaLoader::dl_shared_objects";

done_testing;
