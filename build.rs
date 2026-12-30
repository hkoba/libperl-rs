use libperl_config::*;

fn main() {
    let config = PerlConfig::default();

    // With a shared libperl this adds the rpath to perl's CORE directory;
    // -lperl itself comes from libperl-sys. With a static libperl it is
    // what links libperl.a into the tests and examples of this package
    // (see libperl-config/README.md).
    config.emit_cargo_ldopts();

    config.emit_features(&["useithreads"]);

    config.emit_all_perlapi_versions(10);
}
