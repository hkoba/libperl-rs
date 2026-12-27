//! Enumerate every Perl-level CV the interpreter holds after
//! compiling a program — main program, phase blocks, named subs and
//! the anonymous subs nested in any of them — and count the
//! statements and branch points of those defined in the script file.
//! This is the scan a coverage tool does once per process (GH-31).
//! Nested subs are shown indented under the CV that holds them
//! (GH-37).
//!
//! ```text
//! cargo run --example walker_all_cvs -- -e 'my $f = sub { $_[0] ? 1 : 2 }; sub g { $f->(1) } END { g() }'
//! ```

use std::env;

use libperl_rs::{opcode, CvOrigin, CvWalker, Op, Perl};

#[derive(Default)]
struct Counts {
    statements: usize,
    decisions: usize,
}

fn count(root: Op) -> Counts {
    let mut c = Counts::default();
    // `walk()` rather than a recursion over `kids()`: it also goes
    // into the code of `s///e`, which is not a kid of anything.
    for op in root.walk() {
        // Match on the opcode, not on `op.name()`: no string compares.
        match op.opcode() {
            Some(opcode::OP_NEXTSTATE | opcode::OP_DBSTATE) => c.statements += 1,
            Some(
                opcode::OP_AND
                | opcode::OP_OR
                | opcode::OP_DOR
                | opcode::OP_XOR
                | opcode::OP_COND_EXPR
                | opcode::OP_ANDASSIGN
                | opcode::OP_ORASSIGN
                | opcode::OP_DORASSIGN,
            ) => c.decisions += 1,
            _ => {}
        }
    }
    c
}

fn main() {
    let mut perl = Perl::new();
    // Keep BEGIN blocks around so the walk can see them.
    perl.save_begin_blocks(true);
    perl.parse_env_args(env::args(), env::vars());

    let sv0 = perl.get_sv("0", 0).expect("$0 is always set");
    let main_file = sv0.pv(&perl).to_vec();

    let mut walker = CvWalker::new(&perl);
    walker.walk_tree(&mut |node| {
        let (cv, origin) = (node.cv, node.origin);
        // The main program's tree hangs off PL_main_root.
        let root = match origin {
            CvOrigin::Main => perl.main_root(),
            _ => cv.root_op(),
        };
        let Some(root) = root else { return };
        // Borrowed file name: no String per CV.
        let in_script = match origin {
            CvOrigin::Main => true,
            _ => cv
                .first_cop(&perl)
                .and_then(|cop| cop.file_cstr().map(|f| f.to_bytes() == main_file))
                .unwrap_or(false),
        };
        if !in_script {
            return;
        }
        let c = count(root);
        let name = cv
            .names(&perl)
            .map(|n| n.0)
            .unwrap_or_else(|| "(no name)".to_string());
        println!(
            "{:indent$}{origin:?} {name}{}: {} statements, {} decisions",
            "",
            if cv.is_anon() { " [anon]" } else { "" },
            c.statements,
            c.decisions,
            indent = node.depth * 2
        );
    });
}
