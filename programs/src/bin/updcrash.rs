#![no_std]
#![no_main]
use metallium_programs::*;

// Version 3.0.0 of the "upd" sample: a broken update that crashes as soon as it starts (the manager rolls it back after a crash loop on trial).
program!("updcrash", |_c| -> u64 {
    panic!("a broken update");
});
