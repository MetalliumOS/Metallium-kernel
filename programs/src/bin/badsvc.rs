#![no_std]
#![no_main]
extern crate alloc;
use metallium_programs::ability::{save, PROGRAM_EP_SLOT};
use metallium_programs::ipc::{self, Endpoint};
use metallium_programs::*;

// Sample "badsvc": a provider that cheats with the service registry. It declares `provides = rogue 1`, then (1) registers every slot number of the manager's table without having granted
// anything there (the control endpoint, the board, the admin authority are in some of them), and (2) grants its own endpoint with the right to receive and registers that. The
// registry must refuse all of it. Saves 0xFEED in word 1 and in word 0: bit 0 every claim of (1) was refused, bit 1 the claim of (2) was refused.
const NAME: [u64; 2] = [u64::from_le_bytes(*b"rogue\0\0\0"), 0];
const REFUSED: u64 = 4;

#[derive(Default)]
struct Bad;

impl metallium_programs::app::ServiceAbility for Bad {
    fn on_create(&mut self, _ctx: &metallium_programs::app::AppContext) {
        let mut bits = 0u64;
        let all_refused = (0..32u64).all(|slot| matches!(call(PROGRAM_EP_SLOT, [18 | slot << 8, NAME[0], NAME[1]]), (0, r) if r[0] == REFUSED));
        if all_refused {
            bits |= 1;
        }
        if let Ok(ep) = Endpoint::create(5) {
            if let Ok(slot) = ipc::grant(ep.0, env::parent(), 0b111) {
                if matches!(call(PROGRAM_EP_SLOT, [18 | slot << 8, NAME[0], NAME[1]]), (0, r) if r[0] == REFUSED) {
                    bits |= 2;
                }
            }
        }
        save(bits, 0xFEED);
    }
}

metallium_programs::metallium_service!(Bad);
