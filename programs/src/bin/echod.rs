#![no_std]
#![no_main]
extern crate alloc;
use metallium_programs::app::*;
use metallium_programs::async_rt::recv;
use metallium_programs::*;

// Sample service "echod": provides the service `echo` (version 1): a call [a, b, c] is answered [a + 1, b + 1, c + 1]. Served with the async executor (`recv` does not block the
// thread). Saves 0xFEED in word 1 and the number of calls it has served in word 0 once it is registered.
#[derive(Default)]
struct Echod;

impl ServiceAbility for Echod {
    fn on_create(&mut self, ctx: &AppContext) {
        let Ok(ep) = ctx.services().provide("echo") else {
            println!("[echod] cannot register the echo service");
            return;
        };
        ctx.spawn(async move {
            let mut served = 0u64;
            metallium_programs::ability::save(served, 0xFEED);
            while let Ok(r) = recv(ep).await {
                if r.is_call {
                    let _ = ipc::reply([r.words[0] + 1, r.words[1] + 1, r.words[2] + 1]);
                    served += 1;
                    metallium_programs::ability::save(served, 0xFEED);
                }
            }
        });
    }
}

metallium_service!(Echod);
