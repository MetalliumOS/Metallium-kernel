//! The platform's power and clock service (role 24) of a machine that needs none: there are no clocks, pins or supplies for tasks to ask for. (Such a machine never starts the
//! role; a board whose drivers are tasks but whose devices need clocks, pins or supplies set first supplies its own `powerd.rs`, and the tasks that need them ask it.)
use crate::*;

pub fn powerd() -> ! {
    println!("[powerd] no platform power service on this machine");
    loop {
        sleep(60_000);
    }
}
