//! The conductor's display tests and the colour-bar test card the screen task draws for them (the driver itself is `gpu.rs`).
use crate::gpu::{H, W};
use crate::proto::gpu::*;
use crate::*;

// ---------------------------------------------------------------------------
// the conductor's display tests; the pixels are drawn by the screen task (info.rs)
// ---------------------------------------------------------------------------
/// Colour bars (white, yellow, cyan, green, magenta, red, blue, black), a grey ramp, and a title.
/// # Safety
/// `fb` must be the mapped `W * H` word framebuffer.
pub unsafe fn draw_test_card(fb: *mut u32) {
    const BARS: [u32; 8] = [0xFFFFFF, 0xFFFF00, 0x00FFFF, 0x00FF00, 0xFF00FF, 0xFF0000, 0x0000FF, 0x000000];
    for y in 0..H {
        for x in 0..W {
            let c = if y < H * 2 / 3 {
                BARS[x / (W / 8)]
            } else if y < H * 5 / 6 {
                let v = (x * 255 / (W - 1)) as u32;
                v << 16 | v << 8 | v
            } else {
                0x000040
            };
            // SAFETY: `fb` is the W x H framebuffer mapped by `info_task` (FB_BYTES = W*H*4, checked by the gpu driver's grant); x < W, y < H.
            unsafe { write_volatile(fb.add(y * W + x), c) };
        }
    }
    // SAFETY: the contract: `fb` is `W * H` mapped words; the reference lives for this call only.
    let scale = if W >= 640 { 8 } else { 4 }; // (a narrow screen: a phone held upright)
    font::draw_text(unsafe { core::slice::from_raw_parts_mut(fb, W * H) }, W, (W - 12 * 6 * scale) / 2, H * 5 / 6 + 28, scale, 0xFFFFFF, "METALLIUM-OS");
}

fn flush_all() -> i64 {
    let (st, r) = call(21, [GPU_FLUSH, (W as u64) << 32 | (H as u64) << 48, 0]);
    if st != 0 {
        st
    } else if r[0] != 0 {
        -1
    } else {
        0
    }
}

pub fn gpu_tests() {
    // the screen task draws a test card into the framebuffer and has the driver present it
    let (st, r) = call(23, [crate::info::INFO_CARD, 0, 0]);
    let st = if st != 0 { st } else if r[0] != 0 { -1 } else { 0 };
    // typed protocol: a client of another version is refused with the driver's own, one of ours is accepted (the input driver's twin is in `tty_test`)
    use crate::proto::gpu as proto_gpu;
    let (g_ok, g_bad) = (hello(21, proto_gpu::GPU_HELLO, proto_gpu::VERSION), hello(21, proto_gpu::GPU_HELLO, proto_gpu::VERSION + 1));
    println!("[client] TEST display protocol: a client of another version is refused with the driver's own, one of ours is accepted ({g_ok:?} {g_bad:?}): {}",
        verdict(g_ok == Hello::Ok(proto_gpu::VERSION) && g_bad == Hello::Refused(proto_gpu::VERSION)));
    println!("[client] TEST display: a test card is drawn and the driver presents it (status={st}): {}", verdict(st == 0));
    // The harness takes a screenshot as soon as it sees this line; hold the picture for it.
    println!("[gpu] frame presented");
    sleep(40);

    // an asynchronous present: the driver answers at once and raises a fence when the host has the frame (docs/DRIVER-PLAN.md, stage 7b)
    {
        let full = (W as u64) << 32 | (H as u64) << 48;
        let find_gpu = || (0..64u64).find(|&t| { let r = sysinfo_at(3, t); r[0] as i64 == 0 && r[3] != 0 && r[5] == 12 });
        let async_flag = crate::proto::gpu::PRESENT_ASYNC;
        let no_fence = call(21, [GPU_FLUSH2 | async_flag, full, 0]); // (the flag is ignored without a fence: answered when done, number 0)
        let f = fence_create(12, 0);
        let slot = find_gpu().map_or(-1, |gpu| svc(CAP_GRANT, f as u64, gpu, 1, 0, 0)[0] as i64); // (only the right to raise it)
        let not_a_fence = call(21, [GPU_FENCE, 1, 0]);
        let set = call(21, [GPU_FENCE, slot as u64, 0]);
        let first = call(21, [GPU_FLUSH2 | async_flag, full, 0]);
        let w1 = fence_wait(f as u64, 1, 100);
        let second = call(21, [GPU_FLUSH2 | async_flag, full, 0]);
        let refused = call(21, [GPU_FLUSH2 | async_flag, (W as u64 + 5) << 32 | (H as u64) << 48, 0]); // (a rectangle off the screen: refused like any present, no frame number used)
        let third = call(21, [GPU_FLUSH2 | async_flag, full, 0]);
        let w3 = fence_wait(f as u64, 3, 100);
        let value = fence_poll(f as u64);
        println!("[client] TEST display: without a fence the async flag is ignored (reply {:?}); a slot that is not a fence is refused ({}), a fence is taken ({}): {}",
            no_fence.1, not_a_fence.1[0], set.1[0], verdict(no_fence.0 == 0 && no_fence.1 == [0, 0, 0] && not_a_fence.1[0] == 1 && slot >= 0 && set.1[0] == 0));
        println!("[client] TEST display: an async present is answered with its frame number and the fence reaches it (frames {} {} {}, waits {w1} {w3}, fence {value}, off-screen reply {}): {}",
            first.1[1], second.1[1], third.1[1], refused.1[0],
            verdict(first.1 == [0, 1, 0] && second.1 == [0, 2, 0] && third.1 == [0, 3, 0] && refused.1[0] == 1 && w1 == 0 && w3 == 0 && value >= 3));
        let _ = svc(CAP_REVOKE, f as u64, 1, 0, 0, 0); // (the driver's copy dies with it; the driver then answers presents when done, as before)
        let after = call(21, [GPU_FLUSH2 | async_flag, full, 0]);
        let after2 = call(21, [GPU_FLUSH2 | async_flag, full, 0]);
        println!("[client] TEST display: when the fence is gone the driver goes back to answering presents when done (replies {:?} then {:?}): {}", after.1, after2.1,
            verdict(after2.0 == 0 && after2.1 == [0, 0, 0]));
    }

    // a driver whose device is made to read outside its grant: the IOMMU stops it, it is restarted
    let (st, _) = call(21, [GPU_EVIL, 0, 0]);
    println!("[client] TEST IOMMU stops the display driver's device from reading outside its grant, driver restarted (status={st}): {}", verdict(st == E_DEAD));
    // the restarted driver resets the device and sets the scanout up again; the picture is still in the framebuffer
    let mut st = -1;
    for _ in 0..50 {
        st = flush_all();
        if st == 0 {
            break;
        }
        sleep(2);
    }
    println!("[client] TEST restarted display driver presents the frame again (status={st}): {}", verdict(st == 0));
    println!("[gpu] frame re-presented");

    sleep(40);

    // a display device that never answers: the driver's watchdog restarts it
    let (st, _) = call(21, [GPU_STALL, 0, 0]);
    println!("[client] TEST a display device that never answers is caught by the driver's watchdog, driver restarted (status={st}): {}", verdict(st == E_DEAD));
    let mut st = -1;
    for _ in 0..50 {
        st = flush_all();
        if st == 0 {
            break;
        }
        sleep(2);
    }
    println!("[client] TEST the display driver presents again after the watchdog restart (status={st}): {}", verdict(st == 0));
}
