#![no_std]
#![no_main]
use metallium_programs::*;

static SLEEPER: &[u8] = include_bytes!("../../build/sleeper.bin");

// Holds the spawn capability as slot 0. Starts two sleepers and leaves without waiting: the kernel must end them. Exits
// with their task ids packed (first | second << 8), or 0xFFFF_FFFF - the error.
program!("spawner", |c| {
    if c.arg == 1 {
        // asks for a child with file-system access, which its own spawn capability may not grant
        let mut p = Spawn::new(SLEEPER);
        p.fs = true;
        return 0xFFFF_FFFF - (-spawn(0, &p)) as u64;
    }
    if c.arg == 2 {
        // starts children with file-system sessions until refused: how many it got (the kernel limits a program's share)
        let mut n = 0;
        loop {
            let mut p = Spawn::new(SLEEPER);
            p.fs = true;
            p.heap_pages = 1; // (so that it is the sessions that run out, not the budget)
            if spawn(0, &p) < 0 {
                return n;
            }
            n += 1;
            if n >= 40 {
                return n;
            }
        }
    }
    let a = spawn(0, &Spawn::new(SLEEPER));
    let b = spawn(0, &Spawn::new(SLEEPER));
    if a < 0 || b < 0 {
        return 0xFFFF_FFFF - (-(if a < 0 { a } else { b })) as u64;
    }
    a as u64 | (b as u64) << 8
});
