#![no_std]
#![no_main]
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use metallium_programs::thread;
use metallium_programs::*;

// Hardware floating point and SIMD in a program (the kernel switches a task's vector registers once it uses them: kernel/src/fp.rs). Built for `aarch64-unknown-none`
// (the Makefile's `programs`), so the compiler uses the FP and NEON registers for it; for the soft-float target it still compiles and runs, as integer code, and says so.
//
// Two tasks (this one and a thread) each run the same exact arithmetic many times over, yielding between rounds and being preempted in them. Every number is a
// small multiple of a power of two, so the results are exact and can be checked against integer arithmetic: any vector register of one task that the other (or
// a migration to another core) disturbed shows as a wrong sum. The exit code is the number of wrong results.
static DONE: AtomicU32 = AtomicU32::new(0);
static THREAD_WRONG: AtomicU64 = AtomicU64::new(0);

fn work(seed: u64) -> u64 {
    let mut wrong = 0;
    for round in 0..400u64 {
        let n = 2000 + (seed + round) % 64;
        // a double-precision sum: 0.5 * 0..n, exactly n (n - 1) / 4
        let mut s = 0.0f64;
        for i in 0..n {
            s += i as f64 * 0.5;
        }
        if (s * 4.0) as u64 != n * (n - 1) {
            wrong += 1;
        }
        // a single-precision dot product the compiler vectorises with NEON: sum of (i + seed) * 0.25 * 4 over 256 elements
        let mut a = [0.0f32; 256];
        for (i, x) in a.iter_mut().enumerate() {
            *x = ((i as u64 + seed) % 16) as f32 * 0.25;
        }
        let mut dot = 0.0f32;
        for x in a.iter() {
            dot += *x * 4.0;
        }
        let want: u64 = (0..256u64).map(|i| (i + seed) % 16).sum();
        if dot as u64 != want {
            wrong += 1;
        }
        // division and a conversion back
        let q = (n as f64) / 8.0;
        if (q * 8.0) as u64 != n {
            wrong += 1;
        }
        core::hint::black_box((s, dot, q));
        yield_now();
    }
    wrong
}

extern "C" fn other(_: u64) -> ! {
    THREAD_WRONG.store(work(7), Release);
    thread::exit(&DONE)
}

program!("fpmath", |_c| {
    let hard = cfg!(target_feature = "neon");
    if thread::create_with_kernel_stack(other, 0, 0, 0) < 0 {
        println!("fpmath: no thread");
        return 100;
    }
    let mine = work(3);
    thread::join(&DONE);
    let wrong = mine + THREAD_WRONG.load(Acquire);
    println!("fpmath: hardware FP {}, wrong results {}", if hard { "yes" } else { "no" }, wrong);
    wrong
});
