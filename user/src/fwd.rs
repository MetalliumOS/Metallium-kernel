//! The platform's firmware store (role 26) of a machine that needs none: no device here loads a signed image from the apps side. (Such a machine never starts the role; a board whose
//! devices do supplies its own `fwd.rs`, starts role 26 from `platform::spawn_extra_tasks`, and its tasks ask the store for the image they load.)
use crate::*;

pub fn fwd() -> ! {
    println!("[fwd] no firmware store on this machine");
    loop {
        sleep(60_000);
    }
}
