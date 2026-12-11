//! Showing the console's and the greeter's screens: the display driver's flush through `metallium-surface`, the presenter the desktop uses too.
//!
//! One buffer, synchronous, no fence: these screens are drawn a few times a second at most, and the desktop that takes over opens its own fence and second buffer.
use crate::gpu::{H, W};
use crate::proto::gpu::{BUFFER_SHIFT, GPU_FLIP, GPU_FLUSH2, PRESENT_ASYNC};
use crate::*;
use metallium_surface::{BufferDesc, Format, Presenter, Proto, Rect, Transport};

/// The screen task's slot for the display driver.
const SL_GPU: u64 = 1;

struct GpuLink;

impl Transport for GpuLink {
    fn call(&mut self, words: [u64; 3]) -> Option<[u64; 3]> {
        let (st, r) = call(SL_GPU, words);
        (st == 0).then_some(r)
    }
    // (never reached: there is no fence)
    fn fence_wait(&mut self, fence: u64, value: u64) -> bool {
        fence_wait(fence, value, 20) == 0
    }
    fn fence_close(&mut self, fence: u64) {
        svc(CAP_REVOKE, fence, 1, 0, 0, 0);
    }
}

/// Present `r` of the scanout buffer (the display driver's `W` x `H`), clipped to it.
pub fn flush(r: Rect) {
    let Some(desc) = BufferDesc::new(W as i32, H as i32, W as i32, Format::Xrgb8888) else { return };
    let proto = Proto { flush2: GPU_FLUSH2, flip: GPU_FLIP, async_flag: PRESENT_ASYNC, buffer_shift: BUFFER_SHIFT as u32, back_buffer: 0 };
    let mut p = Presenter::new(GpuLink, proto, desc, 0, false);
    let _ = p.begin_frame();
    let _ = p.end_frame(&[r]);
}

/// Present the whole buffer.
pub fn flush_all() {
    flush(Rect::new(0, 0, W as i32, H as i32));
}
