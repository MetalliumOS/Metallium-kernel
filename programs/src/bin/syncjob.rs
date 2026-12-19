#![no_std]
#![no_main]
extern crate alloc;
use alloc::format;
use metallium_programs::app::AppContext;
use metallium_programs::tasks::{Step, TaskAbility, TaskRun};
use metallium_programs::*;

// The task abilities of the "syncer" sample (one program for both: the manager starts it under the ability's name).
// `fetch` takes two steps, then adds one to the run counter in /data/runs ("COUNT LAST-SCHEDULE-ID") and is done. `slow` writes /data/slow-started and never finishes: the manager
// stops it when its time (the package's `task_seconds`) is up, and it writes /data/slow-cancelled in `on_cancel`.
#[derive(Default)]
struct Job {
    steps: u32,
}

impl TaskAbility for Job {
    fn run(&mut self, _ctx: &AppContext, run: &TaskRun) -> Step {
        self.steps += 1;
        if env::args().next().as_deref() == Some("slow") {
            let _ = fs::write("/data/slow-started", b"1");
            return Step::Continue;
        }
        if self.steps < 2 {
            return Step::Continue;
        }
        let n = fs::read_to_string("/data/runs").ok().and_then(|t| t.split_whitespace().next().and_then(|x| x.parse::<u32>().ok())).unwrap_or(0);
        let _ = fs::write("/data/runs", format!("{} {}", n + 1, run.id).as_bytes());
        Step::Done
    }
    fn on_cancel(&mut self, _ctx: &AppContext, _run: &TaskRun) {
        let _ = fs::write("/data/slow-cancelled", b"1");
    }
}

metallium_task!(Job);
