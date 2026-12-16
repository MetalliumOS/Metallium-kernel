#![no_std]
#![no_main]
extern crate alloc;
use metallium_programs::ability::save;
use metallium_programs::app::*;
use metallium_programs::async_rt::sleep;
use metallium_programs::services::ServiceError;
use metallium_programs::*;

// Sample client "echoc": declares `uses = echo 1` and calls the service every 5 ticks (async), through a `ServiceClient` that finds the provider again after it was restarted.
// Word 0 of what it saves: bits 0..7 (1 the first call was answered right, 2 a service it did not declare (`audio`) is refused, 4 a version the provider does not have is refused),
// the answered calls in bits 8..31, the failed calls from bit 32 on. Word 1 is 0xFEED once the three first checks are done.
#[derive(Default)]
struct Echoc;

impl UIAbility for Echoc {
    fn on_create(&mut self, ctx: &AppContext) {
        let svcs = ctx.services();
        ctx.spawn(async move {
            let mut bits = 0u64;
            let (mut ok, mut failed) = (0u64, 0u64);
            if svcs.connect("audio", 1).err() == Some(ServiceError::Refused) {
                bits |= 2;
            }
            if matches!(svcs.connect("echo", 9).err(), Some(ServiceError::Version(1)) | Some(ServiceError::Unavailable)) {
                bits |= 4;
            }
            let mut client = None;
            loop {
                if client.is_none() {
                    client = svcs.connect("echo", 1).ok();
                }
                match &client {
                    Some(c) => match c.call_async([10, 20, 30]).await {
                        Ok(r) if r == [11, 21, 31] => {
                            ok += 1;
                            bits |= 1;
                        }
                        Ok(_) => failed += 1,
                        Err(_) => {
                            failed += 1;
                            client = None;
                        }
                    },
                    None => failed += 1,
                }
                save(bits | ok << 8 | failed << 32, 0xFEED);
                sleep(5).await;
            }
        });
    }
}

metallium_app!(Echoc);
