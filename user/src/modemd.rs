//! The modem subsystem's task (role 25) of a machine that has none: nothing to start. (Such a machine never starts the role; a board whose modem the application processor boots
//! supplies its own `modemd.rs`: it asks the power service for the modem's clocks and rails, runs the reset sequence and loads the firmware.)
use crate::*;

pub fn modemd() -> ! {
    println!("[modemd] no modem on this machine");
    loop {
        sleep(60_000);
    }
}
