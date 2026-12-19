#![no_std]
#![no_main]
extern crate alloc;
use metallium_programs::ability::{save, PROGRAM_EP_SLOT};
use metallium_programs::msg::*;
use metallium_programs::*;

// Sample "badmsg": a program that declares nothing and abuses the message calls of the program manager with raw calls, without the SDK's checks. It keeps the answers, 4 bits each
// (word 0), and 0xFEED in word 1 when it is done:
//   0 SEND without BEGIN (14: no draft)          1 BEGIN (0)                               2 PART of a field that does not exist (14)
//   3 PART of the action's chunk 2, past its 32 bytes (14)   4 PART of the numbers' chunk 1 (14)   5 a valid draft for `view`, which this program never declared (4: refused)
//   6 SEND again, the draft is used up (14)      7 ACK with nothing in the mailbox (0, harmless)   8 an operation that does not exist (4)
//   9 NOTIFY_POST without `permission = notifications` (4)   10 TASK_SCHEDULE without `permission = tasks` (4)
program!("badmsg", |_c| -> u64 {
    let ask = |w: [u64; 3]| -> u64 {
        match call(PROGRAM_EP_SLOT, w) {
            (0, r) => r[0],
            _ => 15,
        }
    };
    let name = |s: &str| -> (u64, u64) {
        let mut b = [0u8; 16];
        b[..s.len()].copy_from_slice(s.as_bytes());
        (u64::from_le_bytes(b[..8].try_into().unwrap()), u64::from_le_bytes(b[8..].try_into().unwrap()))
    };
    let mut w = 0u64;
    let mut put = |i: u32, r: u64| w |= (r & 15) << (4 * i);
    put(0, ask([OP_INTENT_SEND, 0, 0]));
    put(1, ask([OP_MSG_BEGIN, 0, 0]));
    put(2, ask([OP_MSG_PART | 9 << 8, 1, 2]));
    put(3, ask([OP_MSG_PART | F_ACTION << 8 | 2 << 16, 1, 2]));
    put(4, ask([OP_MSG_PART | F_NUMS << 8 | 1 << 16, 1, 2]));
    let (a, b) = name("view");
    ask([OP_MSG_BEGIN, 0, 0]);
    ask([OP_MSG_PART | F_ACTION << 8, a, b]);
    put(5, ask([OP_INTENT_SEND, 0, 0]));
    put(6, ask([OP_INTENT_SEND, 0, 0]));
    put(7, ask([OP_INTENT_ACK, 0, 0]));
    put(8, ask([31, 0, 0]));
    ask([OP_MSG_BEGIN, 0, 0]);
    ask([OP_MSG_PART | F_TITLE << 8, a, b]);
    put(9, ask([OP_NOTIFY_POST | 1 << 8, 0, 0]));
    let (a, b) = name("fetch");
    put(10, ask([metallium_programs::tasks::OP_TASK_SCHEDULE | 1 << 8 | 1 << 16, a, b]));
    save(w, 0xFEED);
    0
});
