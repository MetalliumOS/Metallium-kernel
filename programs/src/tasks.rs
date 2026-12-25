//! Background tasks: short work the system runs for an application on a schedule, without its window (runtime plan, phase 4).
//!
//! A package declares a *task ability* (`ability = NAME task ENTRY`) and `permission = tasks`. Any of its running abilities asks for a run with
//! [`Tasks::schedule`]: once after a delay, or again and again at an interval. The program manager keeps the schedule (on the data partition, so it survives a
//! restart), starts the task ability when it is due and stops it when its work is done or its time is up. What the manager enforces, not this SDK:
//! * only a program whose manifest says `permission = tasks`, and only its own task abilities; the user can take the permission away (the program's stored policy, bit 7):
//!   then nothing of it is scheduled or run;
//! * at most [`MAX_SCHEDULES`] schedules per program; an interval of at least [`MIN_INTERVAL`] seconds;
//! * a run lasts at most its manifest's `task_seconds` (at most and by default [`MAX_RUN_SECONDS`]): then the task is told to stop (`on_cancel`) and, if it does not, killed;
//! * a task runs in the background scheduling class, never twice at once, and at most two tasks of all programs run together (the others wait their turn);
//! * a run that is due while the task is still running is skipped; a crash is not retried before the next time it is due.
//!
//! A task ability implements [`TaskAbility`] and is declared with [`metallium_task!`]: `run` is called when it starts and again every `tick_interval()` until it says
//! [`Step::Done`]. The [`TaskRun`] it gets says which schedule started it.
use crate::app::AppContext;

/// Schedule a run (program endpoint): `w0 = 40 | id << 8 | after << 16 | every << 40` (`id` 8 bits, `after` and `every` 24 bits of seconds, `every` 0: once), `w1`/`w2` the task ability's name.
pub const OP_TASK_SCHEDULE: u64 = 40;
/// Cancel a schedule: `w0 = 41 | id << 8`. Cancelling one that does not exist is harmless.
pub const OP_TASK_CANCEL: u64 = 41;
/// Control endpoint (the shell, `progctl`): the scheduled task at index `w1`: `[OK, program name (16 bytes in two words)]`.
pub const OP_TASK_LIST: u64 = 42;
/// Control endpoint: details of the task at index `w1`: `[OK, ability | id << 8 | last << 16 | runs << 24, due in seconds | interval << 32]` (`last`: one of the `LAST_` codes).
pub const OP_TASK_INFO: u64 = 43;
/// Control endpoint: run a program's task ability now (`w0 = 44 | ability << 8`, name in `w1`/`w2`), as if a schedule with id 0 had come due.
pub const OP_TASK_RUN: u64 = 44;

pub const MAX_SCHEDULES: usize = 4;
/// Shortest interval of a repeating schedule, in seconds.
pub const MIN_INTERVAL: u32 = 60;
/// Longest run, in seconds.
pub const MAX_RUN_SECONDS: u32 = 30;
/// Longest delay and interval (24 bits of seconds, about 194 days).
pub const MAX_SECONDS: u32 = (1 << 24) - 1;

// what became of a schedule's last run
pub const LAST_NONE: u8 = 0;
pub const LAST_DONE: u8 = 1;
pub const LAST_TIMED_OUT: u8 = 2;
pub const LAST_CRASHED: u8 = 3;
/// It came due while the program's tasks were switched off, or while the task was still running.
pub const LAST_SKIPPED: u8 = 4;
/// Stopped before it was done, but not for its time: the program was stopped, or the user switched its tasks off.
pub const LAST_CANCELLED: u8 = 5;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum TaskError {
    /// The manifest does not say `permission = tasks`, or the user has switched the program's tasks off.
    Refused,
    /// The package has no task ability of that name.
    NoAbility,
    /// The interval is shorter than `MIN_INTERVAL`, a time is longer than `MAX_SECONDS`, or the name is too long.
    Invalid,
    /// The program has `MAX_SCHEDULES` schedules already.
    Busy,
    /// The program is not run by the program manager, or the manager could not do it.
    Failed,
}

fn status(s: u64) -> TaskError {
    match s {
        4 => TaskError::Refused,
        2 => TaskError::NoAbility,
        crate::msg::E_INVALID => TaskError::Invalid,
        crate::msg::E_BUSY => TaskError::Busy,
        _ => TaskError::Failed,
    }
}

/// A run to schedule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schedule {
    /// The application's own number for it: scheduling the same id again replaces the schedule.
    pub id: u8,
    /// The task ability to run (its name in the manifest).
    pub ability: alloc::string::String,
    /// Seconds until the first run.
    pub after: u32,
    /// Seconds between runs; 0 runs it once.
    pub every: u32,
}

impl Schedule {
    /// Run `ability` once, `after` seconds from now.
    pub fn once(id: u8, ability: &str, after: u32) -> Schedule {
        Schedule { id, ability: ability.into(), after, every: 0 }
    }
    /// Run `ability` once at a wall-clock time (`unix_secs`: seconds since 1970; an alarm). `Invalid` when the clock is not set yet (no network time) or the time has passed, or is
    /// more than `MAX_SECONDS` away. A schedule survives a restart by its wall-clock time: one that came due meanwhile runs soon after the manager starts.
    pub fn at(id: u8, ability: &str, unix_secs: u64) -> Result<Schedule, TaskError> {
        let now = crate::time::SystemTime::now().ok_or(TaskError::Invalid)?.unix_secs();
        match unix_secs.checked_sub(now) {
            Some(after) if after <= MAX_SECONDS as u64 => Ok(Schedule::once(id, ability, after as u32)),
            _ => Err(TaskError::Invalid),
        }
    }
    /// Run `ability` every `every` seconds, the first time after one interval.
    pub fn every(id: u8, ability: &str, every: u32) -> Schedule {
        Schedule { id, ability: ability.into(), after: every, every }
    }
    /// Change when the first run is.
    pub fn first_after(mut self, after: u32) -> Schedule {
        self.after = after;
        self
    }
}

/// Background tasks, as an application sees them (`AppContext::tasks`).
#[derive(Clone, Copy)]
pub struct Tasks(pub(crate) ());

impl Tasks {
    /// Ask the manager to run a task ability of this program on a schedule.
    pub fn schedule(&self, s: &Schedule) -> Result<(), TaskError> {
        if s.ability.is_empty() || s.ability.len() > 16 || s.after > MAX_SECONDS || s.every > MAX_SECONDS || (s.every != 0 && s.every < MIN_INTERVAL) {
            return Err(TaskError::Invalid);
        }
        let mut b = [0u8; 16];
        b[..s.ability.len()].copy_from_slice(s.ability.as_bytes());
        let w0 = OP_TASK_SCHEDULE | (s.id as u64) << 8 | (s.after as u64) << 16 | (s.every as u64) << 40;
        match crate::call(crate::ability::PROGRAM_EP_SLOT, [w0, u64::from_le_bytes(b[..8].try_into().unwrap()), u64::from_le_bytes(b[8..].try_into().unwrap())]) {
            (0, r) if r[0] == 0 => Ok(()),
            (0, r) => Err(status(r[0])),
            _ => Err(TaskError::Failed),
        }
    }
    /// Take a schedule back (a run that has started goes on).
    pub fn cancel(&self, id: u8) -> Result<(), TaskError> {
        match crate::call(crate::ability::PROGRAM_EP_SLOT, [OP_TASK_CANCEL | (id as u64) << 8, 0, 0]) {
            (0, r) if r[0] == 0 => Ok(()),
            (0, r) => Err(status(r[0])),
            _ => Err(TaskError::Failed),
        }
    }
}

/// Why a task ability runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskRun {
    /// The id of the schedule that came due (0: started by hand, `prog runtask`).
    pub id: u8,
}

/// What `TaskAbility::run` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The work is done: the task ends.
    Done,
    /// More to do: `run` is called again after `tick_interval()` ticks (async tasks started with `ctx.spawn` run in between).
    Continue,
}

/// Short scheduled work without a window.
pub trait TaskAbility {
    /// Called when the task starts and then every `tick_interval()` ticks until it returns `Step::Done`.
    fn run(&mut self, ctx: &AppContext, run: &TaskRun) -> Step;
    /// The task's time is up (or the user switched its program's tasks off, or the program was stopped) before it was done: stop quickly, keep what is worth keeping.
    fn on_cancel(&mut self, _ctx: &AppContext, _run: &TaskRun) {}
    fn tick_interval(&self) -> u64 {
        10
    }
}

#[doc(hidden)]
pub struct TaskAdapter<A: TaskAbility> {
    app: A,
    ctx: AppContext,
    run: TaskRun,
    done: bool,
}

impl<A: TaskAbility> TaskAdapter<A> {
    pub fn new(app: A, c: &crate::Ctx) -> Self {
        let id = c.argv(2).and_then(|s| s.parse().ok()).unwrap_or(0);
        TaskAdapter { app, ctx: AppContext::new(c.argv(1).or(c.argv(0)).unwrap_or("?"), c.arg), run: TaskRun { id }, done: false }
    }
    fn step(&mut self) {
        if !self.done {
            self.done = self.app.run(&self.ctx, &self.run) == Step::Done;
        }
    }
}

impl<A: TaskAbility> crate::ability::Ability for TaskAdapter<A> {
    fn on_create(&mut self, _restored: Option<(u64, u64)>) {
        self.step();
    }
    fn on_tick(&mut self) {
        self.step();
    }
    fn on_destroy(&mut self) {
        if !self.done {
            self.app.on_cancel(&self.ctx, &self.run);
        }
    }
    fn tick_interval(&self) -> u64 {
        self.app.tick_interval()
    }
    fn poll(&mut self) -> Option<u64> {
        crate::async_rt::run_until_idle()
    }
    fn wants_exit(&self) -> bool {
        self.done
    }
}

/// Declare a task ability: `metallium_task!(Type)` (it must be `Default`), or `metallium_task!(Type, |ctx| expression)`.
#[macro_export]
macro_rules! metallium_task {
    ($t:ty) => {
        $crate::metallium_task!($t, |_c| <$t as ::core::default::Default>::default());
    };
    ($t:ty, $make:expr) => {
        $crate::ability!(stringify!($t), |c: &$crate::Ctx| $crate::tasks::TaskAdapter::new(($make)(c), c));
    };
}
