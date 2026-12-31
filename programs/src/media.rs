//! Media: the camera (`ctx.media().camera()`), for programs whose manifest says `permission = camera`.
//!
//! The kernel gives such a program two capabilities at start: the camera service's endpoint (slot 12, send only) and the camera's frame pool (slot 13, map only, read-only). The service
//! lets one program stream at a time. A frame is *raw* sensor data as the receiver wrote it, packed RAW10: four pixels in five bytes (the top eight bits of each, then one byte holding
//! the four pairs of low bits), `row_bytes` a row. The software image steps that turn it into a picture (`develop`, white balance) are in the camera repository's `metallium-camera`
//! crate, which an application that wants a picture depends on; this module is only the connection.
//!
//! Until the phone's sensor link works, the source is the receiver's test pattern (a counter that climbs by one every four pixels).
use core::cell::Cell;

const EP_SLOT: u64 = 12;
const POOL_SLOT: u64 = 13;
const OP_OPEN: u64 = 1;
const OP_CLOSE: u64 = 2;
const OP_NEXT: u64 = 3;
const OP_RELEASE: u64 = 4;
const OP_SET: u64 = 5;
const OP_STILL: u64 = 6;
const OP_FOCUS: u64 = 7;
/// Buffer `k` of the pool starts at `k * BUF_PITCH` (the service's layout).
const BUF_PITCH: usize = 0x13_0000;
/// Where the service leaves the sensor module's tuning in the pool (`metallium_camera::TUNING_OFFSET`), and how much is there to read.
const TUNING_AT: usize = 0x3F_0000;
const TUNING_BYTES: usize = 4096;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum CameraError {
    /// The manifest does not say `permission = camera`, or this machine has no camera.
    NoCamera,
    /// Another program is streaming.
    Busy,
    /// Every buffer is held: drop a [`Frame`] first.
    NoBuffer,
    /// The camera hardware did not deliver.
    Hardware,
    /// The call failed (the service is not running, or answered something unexpected).
    Failed,
}

#[derive(Clone, Copy)]
pub struct Media(pub(crate) ());

impl Media {
    /// Open the camera (the first program to ask streams; others get [`CameraError::Busy`] until it closes or ends).
    pub fn camera(&self) -> Result<Camera, CameraError> {
        let (st, r) = crate::call(EP_SLOT, [OP_OPEN, 0, 0]);
        if st < 0 {
            return Err(CameraError::NoCamera);
        }
        match r[0] {
            0 => {}
            1 => return Err(CameraError::Busy),
            4 => return Err(CameraError::Hardware),
            _ => return Err(CameraError::Failed),
        }
        let pool = crate::map_anywhere(POOL_SLOT, false);
        if pool < 0 {
            let _ = crate::call(EP_SLOT, [OP_CLOSE, 0, 0]);
            return Err(CameraError::NoCamera);
        }
        let (width, height) = (r[1] as u32 as usize, (r[1] >> 32) as usize);
        let (frame_bytes, buffers) = (r[2] as u32 as usize, (r[2] >> 32) as usize);
        Ok(Camera { pool: pool as usize, width, height, frame_bytes, buffers, held: Cell::new(0) })
    }
}

/// An open camera. Closed when dropped.
pub struct Camera {
    pool: usize,
    width: usize,
    height: usize,
    frame_bytes: usize,
    buffers: usize,
    held: Cell<u32>,
}

/// A frame: borrows its buffer from the camera until dropped.
pub struct Frame<'a> {
    camera: &'a Camera,
    index: usize,
    /// The receiver's frame counter.
    pub sequence: u64,
}

impl Camera {
    pub fn width(&self) -> usize {
        self.width
    }
    pub fn height(&self) -> usize {
        self.height
    }
    /// The block the service left about its sensor module (`metallium_camera::Tuning::from_bytes` reads it; it says so if there is none).
    pub fn tuning(&self) -> &[u8] {
        // SAFETY: the pool is mapped read-only for as long as the camera lives and is larger than this; the service writes the block while it answers OPEN, before this client has the camera.
        unsafe { core::slice::from_raw_parts((self.pool + TUNING_AT) as *const u8, TUNING_BYTES) }
    }
    /// Bytes in a row of the packed RAW10 frame.
    pub fn row_bytes(&self) -> usize {
        self.width / 4 * 5
    }
    /// Set the sensor's exposure (in lines, 1..=780) and analogue gain (256 is 1x, up to 16x; the service turns it into its sensor's code), for the frames that follow
    /// (a frame or two later). The receiver's test pattern ignores it. Returns whether the service accepted it.
    pub fn set_exposure(&self, lines: u32, gain: u32) -> bool {
        let (st, r) = crate::call(EP_SLOT, [OP_SET, lines as u64, gain as u64]);
        st >= 0 && r[0] == 0
    }

    /// Move the lens: 0 (rest) ..= 2047. False if the module has no lens motor or the camera is not live.
    pub fn set_focus(&self, position: u32) -> bool {
        let (st, r) = crate::call(EP_SLOT, [OP_FOCUS, position as u64, 0]);
        st >= 0 && r[0] == 0
    }

    /// Take a still picture: the sensor changes to its binned mode, settles with `exposure_lines` (counted as in [`Camera::set_exposure`]) and `gain`, and one frame comes back;
    /// the viewfinder mode returns after. Takes about a second, and the viewfinder's frames are gone meanwhile (drop any held [`Frame`] first). The picture stays valid until the next call.
    pub fn still(&self, exposure_lines: u32, gain: u32) -> Option<Still<'_>> {
        let (st, r) = crate::call(EP_SLOT, [OP_STILL, exposure_lines as u64, gain as u64]);
        if st < 0 || r[0] != 0 {
            return None;
        }
        let (width, height) = ((r[1] & 0xFFFF_FFFF) as usize, (r[1] >> 32) as usize);
        let (offset, row_bytes) = ((r[2] & 0xFFFF_FFFF) as usize, (r[2] >> 32) as usize);
        (width > 0 && height > 0 && row_bytes >= width / 4 * 5).then_some(Still { camera: self, width, height, row_bytes, offset })
    }

    /// Take the next frame (the service captures one; this waits for it).
    pub fn next(&self) -> Result<Frame<'_>, CameraError> {
        let (st, r) = crate::call(EP_SLOT, [OP_NEXT, 0, 0]);
        if st < 0 {
            return Err(CameraError::Failed);
        }
        match r[0] {
            0 if (r[1] as usize) < self.buffers => {
                self.held.set(self.held.get() | 1 << r[1]);
                Ok(Frame { camera: self, index: r[1] as usize, sequence: r[2] })
            }
            3 => Err(CameraError::NoBuffer),
            4 => Err(CameraError::Hardware),
            _ => Err(CameraError::Failed),
        }
    }
}

/// A still picture (see [`Camera::still`]): packed RAW10 like a [`Frame`], in the pool.
pub struct Still<'a> {
    camera: &'a Camera,
    pub width: usize,
    pub height: usize,
    /// Bytes in a row.
    pub row_bytes: usize,
    offset: usize,
}

impl Still<'_> {
    pub fn data(&self) -> &[u8] {
        // SAFETY: the pool is mapped read-only for as long as the camera lives and the service has put the picture inside it (it checked the size against the pool); it is not written until the next
        // request, and `still` borrows the camera.
        unsafe { core::slice::from_raw_parts((self.camera.pool + self.offset) as *const u8, self.row_bytes * self.height) }
    }
}

impl Frame<'_> {
    /// The frame's bytes: packed RAW10, `Camera::row_bytes` a row, `Camera::height` rows.
    pub fn data(&self) -> &[u8] {
        // SAFETY: the pool is mapped read-only for as long as the camera lives (never unmapped), the buffer lies inside it, and the service does not write a buffer that is held.
        unsafe { core::slice::from_raw_parts((self.camera.pool + self.index * BUF_PITCH) as *const u8, self.camera.frame_bytes) }
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        self.camera.held.set(self.camera.held.get() & !(1 << self.index));
        let _ = crate::call(EP_SLOT, [OP_RELEASE, self.index as u64, 0]);
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        let _ = crate::call(EP_SLOT, [OP_CLOSE, 0, 0]);
    }
}
