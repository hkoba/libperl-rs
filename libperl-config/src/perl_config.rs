use super::process_util::*;

use super::PerlCommand;

use std::collections::HashMap;

type ConfigDict = HashMap<String, String>;

use chrono::prelude::*;

pub struct PerlConfig {
    command: PerlCommand,
    pub dict: ConfigDict,
}

impl Default for PerlConfig {
     fn default() -> Self {
        let cmd = PerlCommand::default();
        let dict = read_config(&cmd, &[]).expect("Failed to read Config.pm");
        Self {
            command: cmd,
            dict: dict,
        }
    }
}

impl PerlConfig {

    pub fn new(perl: &str) -> Self {
        let cmd = PerlCommand::new(perl);
        let dict = read_config(&cmd, &[]).expect("Failed to read Config.pm");
        Self {
            command: cmd,
            dict: dict,
        }
    }

    pub fn command(&self, args: &[&str]) -> Command {
        self.command.command(args)
    }

    pub fn read_ccopts(&self) -> Result<Vec<String>, Error> {
        self.command.read_ccopts()
    }

    pub fn read_ldopts(&self) -> Result<Vec<String>, Error> {
        self.command.read_ldopts()
    }

    pub fn is_defined(&self, name: &str) -> Result<bool, Error> {
        if let Some(value) = self.dict.get(name) {
            Ok(value == "define")
        } else {
            Err(other_error("No such entry".to_string()))
        }
    }

    /// True when this perl has a shared libperl (`useshrplib=true`).
    pub fn has_shared_libperl(&self) -> bool {
        self.dict.get("useshrplib").map(|s| s.as_str()) == Some("true")
    }

    /// Emits the `cargo:` link directives for this perl.
    ///
    /// With a shared libperl, `-lperl` and the other libraries of
    /// `ExtUtils::Embed`'s `ldopts` are linked into every product.
    ///
    /// With a static libperl (`useshrplib` not `true`), what is right
    /// depends on the product, so the directives are per target kind:
    ///
    /// - executables (bins, tests, examples, benches) get the whole of
    ///   `libperl.a` and export its symbols, so that the XS modules
    ///   they load later can resolve `Perl_*` from them;
    ///   they are linked with `-no-pie` when the objects of `libperl.a`
    ///   are not position independent;
    /// - a cdylib (an XS module) gets no libperl at all. The perl
    ///   executable that loads it holds the interpreter, and the
    ///   `Perl_*` symbols are resolved from there, as for an XS module
    ///   written in C.
    ///
    /// Cargo applies per-kind link arguments only to the targets of
    /// the package whose build script emits them. With a static perl,
    /// a package that builds an executable must therefore call this
    /// from its own `build.rs`.
    pub fn emit_cargo_ldopts(&self) {
        if self.has_shared_libperl() {
            self.command.emit_cargo_ldopts()
        } else {
            self.emit_cargo_static_ldopts()
        }
    }

    /// Whether the objects in a static libperl can be linked into a
    /// position independent executable: whether perl's C compiler,
    /// with the flags perl was compiled with, produces position
    /// independent code. Compilers of Debian and Ubuntu do by default;
    /// an unconfigured gcc does not.
    ///
    /// Assumes that they can when the compiler cannot be asked.
    fn libperl_objects_are_pic(&self) -> bool {
        let get = |k: &str| self.dict.get(k).cloned().unwrap_or_default();
        let mut words: Vec<String> = Vec::new();
        for key in ["cc", "ccflags", "optimize"] {
            words.extend(get(key).split_whitespace().map(String::from));
        }
        let Some((cc, flags)) = words.split_first() else { return true };
        let output = std::process::Command::new(cc)
            .args(flags)
            .args(["-dM", "-E", "-x", "c", "/dev/null"])
            .output();
        match output {
            Ok(out) if out.status.success() => {
                let macros = String::from_utf8_lossy(&out.stdout);
                macros.lines().any(|l| {
                    l.starts_with("#define __PIC__ ") || l.starts_with("#define __PIE__ ")
                })
            }
            _ => true,
        }
    }

    fn emit_cargo_static_ldopts(&self) {
        let ldopts = self.read_ldopts().unwrap();
        println!("# perl ldopts = {:?} (static libperl)", ldopts);

        let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
        let apple = matches!(target_os.as_str(), "macos" | "ios");

        // The archive is named by path: `-lperl` would let the linker
        // choose, and whole-archive must apply to exactly this file.
        let archlib = self.dict.get("archlibexp")
            .or_else(|| self.dict.get("archlib"))
            .expect("archlib in Config.pm");
        let libperl_name = self.dict.get("libperl")
            .map(|s| s.as_str()).filter(|s| !s.is_empty())
            .unwrap_or("libperl.a");
        let libperl = std::path::Path::new(archlib).join("CORE").join(libperl_name);
        let libperl = libperl.display();

        let mut exe_args: Vec<String> = Vec::new();
        // A static link takes only the objects that are referenced;
        // XS modules loaded later call functions nothing here does.
        if apple {
            exe_args.push(format!("-Wl,-force_load,{}", libperl));
        } else {
            exe_args.push("-Wl,--whole-archive".to_string());
            exe_args.push(libperl.to_string());
            exe_args.push("-Wl,--no-whole-archive".to_string());
        }
        // The libraries libperl.a needs come after it, as link
        // arguments: a `rustc-link-lib` would be placed before it and
        // dropped by --as-needed.
        for opt in ldopts.iter() {
            if opt.starts_with("-L") || (opt.starts_with("-l") && opt != "-lperl") {
                exe_args.push(opt.clone());
            }
        }
        if !apple {
            exe_args.push("-Wl,--export-dynamic".to_string());
        }
        // rustc links position independent executables. A libperl.a
        // whose objects are not position independent cannot go into
        // one; the executable is then linked as a fixed-position one.
        if !apple && !self.libperl_objects_are_pic() {
            exe_args.push("-no-pie".to_string());
        }

        let targets = PackageTargets::of_this_package();
        if !targets.cdylib {
            // Nothing here must stay free of libperl: every link
            // product of the package, unit tests included.
            for arg in exe_args.iter() {
                println!("cargo:rustc-link-arg={}", arg);
            }
        } else {
            // Cargo rejects a per-kind instruction from a package that
            // has no target of that kind, so only those that exist.
            // The unit tests of the library itself are of no kind and
            // get nothing.
            for kind in targets.executable_kinds.iter() {
                for arg in exe_args.iter() {
                    println!("cargo:rustc-link-arg-{}={}", kind, arg);
                }
            }
        }

        // ELF allows undefined symbols in a shared object; Mach-O must
        // be told that they are looked up when it is loaded.
        if apple && targets.cdylib {
            println!("cargo:rustc-cdylib-link-arg=-Wl,-undefined,dynamic_lookup");
        }
    }

    pub fn perl_api_version(&self) -> i32 {
        let config = &self.dict["PERL_API_VERSION"];
        let config = config.trim();
        i32::from_str_radix(String::from(config).trim(), 10).unwrap()
    }

    pub fn emit_all_perlapi_versions(&self, min: i32) {
        let local_time = Local::now();
        let current_year = local_time.year();
        println!("# curyear = {}", current_year);
        let yearly_perl_ver = self.yearly_perl_version(current_year);
        println!("# yearly perl = {}", yearly_perl_ver);
        self.emit_perlapi_vers(min, yearly_perl_ver)
    }

    pub fn yearly_perl_version(&self, year: i32) -> i32 {
        (year - 2004) * 2
    }

    pub fn emit_perlapi_vers(&self, min: i32, max: i32) {
        let ver = self.perl_api_version();
        for v in min..=max {
            if v % 2 == 1 {
                continue;
            }
            // Emit check-cfg for all possible versions (Rust 1.80+)
            println!("cargo::rustc-check-cfg=cfg(perlapi_ver{})", v);
            if ver >= v {
                println!("cargo:rustc-cfg=perlapi_ver{}", v);
            }
        }
    }

    pub fn emit_features(&self, configs: &[&str]) {
        for &cfg in configs.iter() {
            println!("# perl config {} = {:?}", cfg, self.dict.get(&String::from(cfg)));
            // Emit check-cfg for all features (Rust 1.80+)
            println!("cargo::rustc-check-cfg=cfg(perl_{})", cfg);
            if self.is_defined(cfg).unwrap() {
                println!("cargo:rustc-cfg=perl_{}", cfg);
            }
        }
    }
}

/// What the package whose build script is running builds, as far as
/// the choice of link arguments needs to know. Cargo does not tell a
/// build script; this reads `Cargo.toml` and applies cargo's rules for
/// finding targets.
struct PackageTargets {
    cdylib: bool,
    /// Of "bins", "tests", "examples", "benches": those the package has.
    executable_kinds: Vec<&'static str>,
}

impl PackageTargets {
    fn of_this_package() -> Self {
        let dir = std::path::PathBuf::from(
            std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string()));
        let manifest = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap_or_default();
        // The answer depends on the manifest, and for a package with
        // a cdylib on which target directories exist. A build script
        // that names its own rerun conditions is not rerun for these
        // otherwise.
        println!("cargo:rerun-if-changed=Cargo.toml");

        let cdylib = regex::Regex::new(r#"(?m)^\s*crate[-_]type\s*=\s*\[[^\]]*"cdylib""#)
            .unwrap().is_match(&manifest);

        // `<dir>/<name>.rs` and `<dir>/<name>/main.rs` are targets.
        let has_targets_in = |sub: &str| -> bool {
            let Ok(entries) = std::fs::read_dir(dir.join(sub)) else { return false };
            entries.flatten().any(|e| {
                let path = e.path();
                path.extension().is_some_and(|x| x == "rs") || path.join("main.rs").is_file()
            })
        };
        let declared = |table: &str| manifest.contains(&format!("[[{}]]", table));

        let mut executable_kinds = Vec::new();
        if cdylib {
            for sub in ["src/bin", "tests", "examples", "benches"] {
                if dir.join(sub).is_dir() {
                    println!("cargo:rerun-if-changed={}", sub);
                }
            }
        }
        if dir.join("src/main.rs").is_file() || has_targets_in("src/bin") || declared("bin") {
            executable_kinds.push("bins");
        }
        if has_targets_in("tests") || declared("test") {
            executable_kinds.push("tests");
        }
        if has_targets_in("examples") || declared("example") {
            executable_kinds.push("examples");
        }
        if has_targets_in("benches") || declared("bench") {
            executable_kinds.push("benches");
        }
        Self { cdylib, executable_kinds }
    }
}

fn read_config(cmd: &PerlCommand, configs: &[&str]) -> Result<ConfigDict, Error> {
    let config = cmd.read_raw_config(configs)?;
    let lines = config.lines().map(String::from).collect();
    Ok(lines_to_hashmap(lines))
}

fn lines_to_hashmap(lines: Vec<String>) -> ConfigDict {
    let mut dict = HashMap::new();
    for line in lines.iter() {
        let kv: Vec<String> = line.splitn(2, '\t').map(String::from).collect();
        if kv.len() == 2 {
            dict.insert(kv[0].clone(), kv[1].clone());
        }
    }
    dict
}
