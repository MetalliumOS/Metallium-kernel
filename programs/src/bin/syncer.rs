#![no_std]
#![no_main]
extern crate alloc;
use metallium_programs::app::*;
use metallium_programs::tasks::{Schedule, TaskError, OP_TASK_SCHEDULE};
use metallium_programs::*;

// Sample "syncer": schedules its task abilities (`permission = tasks`, `task_seconds = 2`) and records what the manager answered, 4 bits each in word 0
// (0 accepted, 1 refused, 2 no such task ability, 3 invalid, 4 busy, 5 failed), 0xFEED in word 1:
//   0 `fetch` once after 1 s (id 1)            1 `fetch` every 30 s, sent raw past the SDK's own check (invalid: shorter than the 60 s minimum)
//   2 `main`, which is not a task (no ability)  3 `slow` every 60 s, the first after 1 s (id 4)   4 `fetch` every hour (id 5)   5 `fetch` once in an hour (id 6, the fourth)
//   6 a fifth (id 7: busy)                      7 cancelling id 6                                8 id 7 again, now that there is room
#[derive(Default)]
struct Syncer;

fn code(r: Result<(), TaskError>) -> u64 {
    match r {
        Ok(()) => 0,
        Err(TaskError::Refused) => 1,
        Err(TaskError::NoAbility) => 2,
        Err(TaskError::Invalid) => 3,
        Err(TaskError::Busy) => 4,
        Err(TaskError::Failed) => 5,
    }
}

impl UIAbility for Syncer {
    fn on_create(&mut self, ctx: &AppContext) {
        let t = ctx.tasks();
        let raw = match call(ability::PROGRAM_EP_SLOT, [OP_TASK_SCHEDULE | 2 << 8 | 1 << 16 | 30 << 40, u64::from_le_bytes(*b"fetch\0\0\0"), 0]) {
            (0, r) if r[0] == 0 => 0,
            (0, r) if r[0] == msg::E_INVALID => 3,
            _ => 5,
        };
        let r = [
            code(t.schedule(&Schedule::once(1, "fetch", 1))),
            raw,
            code(t.schedule(&Schedule::once(3, "main", 1))),
            code(t.schedule(&Schedule::every(4, "slow", 60).first_after(1))),
            code(t.schedule(&Schedule::every(5, "fetch", 3600))),
            code(t.schedule(&Schedule::once(6, "fetch", 3600))),
            code(t.schedule(&Schedule::once(7, "fetch", 3600))),
            code(t.cancel(6)),
            code(t.schedule(&Schedule::once(7, "fetch", 3600))),
        ];
        let w = r.iter().enumerate().fold(0u64, |a, (i, v)| a | v << (4 * i));
        ctx.save_state(w, 0xFEED);
    }
}

metallium_app!(Syncer);
