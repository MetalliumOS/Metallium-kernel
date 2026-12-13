//! Floating point and SIMD for programs.
//!
//! The kernel itself is built soft-float and never touches the vector registers, so a task's `V0..V31`, `FPCR` and `FPSR` are in the hardware while it runs and
//! nowhere else. A task that never uses them costs nothing: `CPACR_EL1.FPEN` is set to trap EL0, and the task's first FP or SIMD instruction takes the trap
//! (`first_use`), which gives the task a page for its registers and turns the instructions on for it. From then on `switch_out` saves the registers when the
//! task leaves a core and `switch_in` restores them on whichever core it comes to (and turns the instructions back off for a task that has none), so a
//! task that moves between cores takes its registers along.
use crate::table::Table;
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// What the kernel keeps for each task: the page its registers are saved in (0: none yet; it is kept for the next task that has the id) and whether the task has
/// used the unit since it started.
pub struct Slot {
    page: AtomicUsize,
    on: AtomicBool,
}

static SLOTS: Table<Slot> = Table::new();

/// `CPACR_EL1.FPEN`: 0b01 traps EL0's FP and SIMD instructions (EL1 may use them, which the save and load below need); 0b11 lets both through.
const FPEN_TRAP: u64 = 1 << 20;
const FPEN_ON: u64 = 3 << 20;

/// Registers saved: 32 128-bit vectors, then FPCR and FPSR (two 64-bit words).
pub const STATE_BYTES: usize = 32 * 16 + 16;

global_asm!(
    ".arch armv8-a+fp+simd",
    ".global metallium_fp_save",
    "metallium_fp_save:",
    "stp q0, q1, [x0, #0]",
    "stp q2, q3, [x0, #32]",
    "stp q4, q5, [x0, #64]",
    "stp q6, q7, [x0, #96]",
    "stp q8, q9, [x0, #128]",
    "stp q10, q11, [x0, #160]",
    "stp q12, q13, [x0, #192]",
    "stp q14, q15, [x0, #224]",
    "stp q16, q17, [x0, #256]",
    "stp q18, q19, [x0, #288]",
    "stp q20, q21, [x0, #320]",
    "stp q22, q23, [x0, #352]",
    "stp q24, q25, [x0, #384]",
    "stp q26, q27, [x0, #416]",
    "stp q28, q29, [x0, #448]",
    "stp q30, q31, [x0, #480]",
    "mrs x1, fpcr",
    "mrs x2, fpsr",
    "add x0, x0, #512",
    "stp x1, x2, [x0]",
    "ret",
    ".global metallium_fp_load",
    "metallium_fp_load:",
    "ldp q0, q1, [x0, #0]",
    "ldp q2, q3, [x0, #32]",
    "ldp q4, q5, [x0, #64]",
    "ldp q6, q7, [x0, #96]",
    "ldp q8, q9, [x0, #128]",
    "ldp q10, q11, [x0, #160]",
    "ldp q12, q13, [x0, #192]",
    "ldp q14, q15, [x0, #224]",
    "ldp q16, q17, [x0, #256]",
    "ldp q18, q19, [x0, #288]",
    "ldp q20, q21, [x0, #320]",
    "ldp q22, q23, [x0, #352]",
    "ldp q24, q25, [x0, #384]",
    "ldp q26, q27, [x0, #416]",
    "ldp q28, q29, [x0, #448]",
    "ldp q30, q31, [x0, #480]",
    "add x0, x0, #512",
    "ldp x1, x2, [x0]",
    "msr fpcr, x1",
    "msr fpsr, x2",
    "ret",
);

extern "C" {
    fn metallium_fp_save(area: *mut u8);
    fn metallium_fp_load(area: *const u8);
}

fn set_cpacr(v: u64) {
    // SAFETY: CPACR_EL1 controls only whether EL0 (and EL1) FP and SIMD instructions trap; no memory is accessed.
    unsafe { asm!("msr cpacr_el1, {}", "isb", in(reg) v, options(nomem, nostack)) };
}

pub fn init(n: usize) {
    SLOTS.init(n, |_| Slot { page: AtomicUsize::new(0), on: AtomicBool::new(false) });
}

/// The task is gone or restarted: it starts with no use of the unit (its page stays for the next task with the id).
pub fn forget(tid: usize) {
    SLOTS[tid].on.store(false, Ordering::Relaxed);
}

/// `tid` leaves this core: keep its registers if it has any. (The unit is still on for EL1 here.)
pub fn switch_out(tid: usize) {
    let s = &SLOTS[tid];
    if s.on.load(Ordering::Relaxed) {
        // SAFETY: `page` is the page `first_use` took for this task (kernel-owned, `STATE_BYTES` fit, 16-byte aligned); only the core running the task gets here.
        unsafe { metallium_fp_save(s.page.load(Ordering::Relaxed) as *mut u8) };
    }
}

/// `tid` comes to this core: give it its registers and let it use the unit, or make its first use trap.
pub fn switch_in(tid: usize) {
    let s = &SLOTS[tid];
    if s.on.load(Ordering::Relaxed) {
        set_cpacr(FPEN_ON);
        // SAFETY: as in `switch_out`; the page holds what `switch_out` saved (or the zeros `first_use` wrote).
        unsafe { metallium_fp_load(s.page.load(Ordering::Relaxed) as *const u8) };
    } else {
        set_cpacr(FPEN_TRAP);
    }
}

/// A task's FP or SIMD instruction trapped: turn the unit on for it with zeroed registers. False if there is no memory for its page (the task is then killed like
/// any other that makes an instruction the kernel will not run).
pub fn first_use(tid: usize) -> bool {
    let s = &SLOTS[tid];
    if s.on.load(Ordering::Relaxed) {
        return false; // (it traps with the unit on: not ours)
    }
    if s.page.load(Ordering::Relaxed) == 0 {
        let Some(pa) = crate::mem::alloc_contig(1, crate::mem::OWNER_KERNEL) else { return false };
        s.page.store(crate::frame::phys::va(pa), Ordering::Relaxed);
    }
    let page = s.page.load(Ordering::Relaxed) as *mut u8;
    // SAFETY: the page is the kernel's own, one page long, and `STATE_BYTES` is less than that.
    unsafe { core::ptr::write_bytes(page, 0, STATE_BYTES) };
    s.on.store(true, Ordering::Relaxed);
    set_cpacr(FPEN_ON);
    // SAFETY: the page was just zeroed: all registers, FPCR (round to nearest, no traps) and FPSR start clear.
    unsafe { metallium_fp_load(page) };
    true
}
