//! XS part of `LibPerlRs::Demo::Hello`.

#![allow(non_snake_case)]

use libperl_rs::{IV, xs_boot, xs_sub};

/// `LibPerlRs::Demo::Hello::hello($name)`
#[xs_sub]
fn hello(name: &str) -> String {
    format!("Hello, {name}!")
}

/// `LibPerlRs::Demo::Hello::add($a, $b)`
#[xs_sub]
fn add(a: IV, b: IV) -> IV {
    a + b
}

xs_boot! {
    package = "LibPerlRs::Demo::Hello";
    subs = [hello, add];
}
