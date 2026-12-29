//! Audio playback: `Stream::open(rate, channels)` gives the program a stream of its own into the audio service, which mixes every program's stream (each with its own volume)
//! and the system volume into the loudspeaker.
//!
//! The service's endpoint is in the program's slot 14 (the kernel puts it there for every program on a machine that has audio). A stream is a ring in shared memory the service
//! makes for this program on `open`: page 0 is a control block, the pages after it hold [`RING_FRAMES`] frames of 48 kHz stereo 16 bit samples (a frame is left | right << 16). The program
//! writes frames and advances the write index; the service reads them and advances the read index. [`Stream::write`] takes any rate and one or two channels and converts to the ring's format
//! (a linear resampler, a mono sample on both sides), so a program does not need to know the speaker's format.
//!
//! Playing needs no permission (the volume is the user's). A stream ends when it is dropped, or when the program does.
//!
//! Recording ([`Recorder`]) is the phone's microphone: 48 kHz, mono, 16 bit. It needs the microphone permission (declared in the manifest, allowed by the user: ask with
//! `permissions::request(Permission::Microphone)` from the main task). The service starts a recording only for a program the user has allowed the microphone: the program manager gives those (and only those) the
//! microphone endpoint when it starts them, and starts the program again when the answer changes. One program records at a time; playback and recording can run together.
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

const EP_SLOT: u64 = 14;
/// The control endpoint (only SystemUI and Settings have it): the system volume.
const CTL_SLOT: u64 = 16;
const OP_KICK: u64 = 1;
const OP_OPEN: u64 = 2;
const OP_CLOSE: u64 = 3;
const OP_VOLUME: u64 = 4;
const OP_MASTER: u64 = 5;
const OP_MASTER_GET: u64 = 6;
/// The microphone endpoint (kernel `EP_AUDIO_MIC`, child slot 17): only programs the user has allowed the microphone have it.
const MIC_SLOT: u64 = 17;
const OP_REC_OPEN: u64 = 7;
const OP_REC_CLOSE: u64 = 8;
const OP_REC_STATE: u64 = 9;
/// The recording ring (the service's `REC_PAGES`): 32768 samples, 0.68 s.
const REC_SAMPLES: u32 = 16 * 2048;
/// The ring's size in frames (the service's `STREAM_PAGES` data pages): 0.68 s.
pub const RING_FRAMES: u32 = 32 * 4096 / 4;
const DATA_OFF: usize = 4096;
// the control block (u32 words), as the service's
const C_WRITE: usize = 0;
const C_READ: usize = 1;
const C_STATE: usize = 2;
const C_FLUSH: usize = 3;
const C_UNDERRUNS: usize = 4;
/// The speaker's rate.
pub const RATE: u32 = 48_000;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum AudioError {
    /// This machine has no audio, or the service is not running.
    NoAudio,
    /// Every stream the service has is taken.
    Busy,
    /// A rate or channel count the stream cannot convert (rates 8000..=192000, one or two channels).
    Format,
    /// The call failed.
    Failed,
}

fn ctl(ring: usize, word: usize) -> *mut u32 {
    (ring + word * 4) as *mut u32
}

/// One program's stream into the loudspeaker. Ended when dropped.
pub struct Stream {
    ring: usize,
    id: u64,
    rate: u32,
    channels: u16,
    /// The resampler's position between the last two input frames, in 1/65536, and the last frame read.
    phase: u32,
    last: [i16; 2],
    first: bool,
}

impl Stream {
    /// Open a stream that takes `channels` (1 or 2) interleaved 16-bit samples at `rate` Hz.
    pub fn open(rate: u32, channels: u16) -> Result<Stream, AudioError> {
        if !(8_000..=192_000).contains(&rate) || !(1..=2).contains(&channels) {
            return Err(AudioError::Format);
        }
        let (st, r) = crate::call(EP_SLOT, [OP_OPEN, 0, 0]);
        if st < 0 {
            return Err(AudioError::NoAudio);
        }
        match r[0] {
            0 => {}
            1 => return Err(AudioError::Busy),
            _ => return Err(AudioError::Failed),
        }
        let ring = crate::map_anywhere(r[1], true);
        if ring < 0 {
            let _ = crate::call(EP_SLOT, [OP_CLOSE, r[2], 0]);
            return Err(AudioError::Failed);
        }
        Ok(Stream { ring: ring as usize, id: r[2], rate, channels, phase: 0, last: [0; 2], first: true })
    }

    fn get(&self, word: usize) -> u32 {
        // SAFETY: the control block of the ring mapped in `open` (the service made it a page and more); aligned, volatile because the service shares it.
        unsafe { read_volatile(ctl(self.ring, word)) }
    }

    fn set(&self, word: usize, v: u32) {
        // SAFETY: as `get`.
        unsafe { write_volatile(ctl(self.ring, word), v) }
    }

    /// Frames waiting to be played.
    pub fn queued(&self) -> u32 {
        self.get(C_WRITE).wrapping_sub(self.get(C_READ))
    }

    /// How many times the speaker ran out of this stream's sound.
    pub fn underruns(&self) -> u32 {
        self.get(C_UNDERRUNS)
    }

    fn kick(&self) {
        fence(Ordering::SeqCst);
        if self.get(C_STATE) == 0 {
            let _ = crate::call(EP_SLOT, [OP_KICK, 0, 0]);
        }
    }

    fn put(&self, w: u32, frame: u32) {
        let at = self.ring + DATA_OFF + (w % RING_FRAMES) as usize * 4;
        // SAFETY: the index is reduced modulo the ring's frames, so it stays inside its data pages; the caller checked the ring has room (the service has finished reading the slot).
        unsafe { write_volatile(at as *mut u32, frame) }
    }

    /// Queue samples (interleaved, `channels` of them to a frame, at the rate given to `open`) without waiting: returns how many *samples of the input* were taken (the ring may be full;
    /// call again with the rest).
    pub fn try_write(&mut self, samples: &[i16]) -> usize {
        let ch = self.channels as usize;
        let (w0, r) = (self.get(C_WRITE), self.get(C_READ));
        let mut w = w0;
        let mut used = 0; // input frames consumed
        let frames = samples.len() / ch;
        let frame_at = |i: usize| -> [i16; 2] {
            if ch == 1 {
                [samples[i], samples[i]]
            } else {
                [samples[2 * i], samples[2 * i + 1]]
            }
        };
        if self.rate == RATE {
            while used < frames && RING_FRAMES - w.wrapping_sub(r) > 0 {
                let f = frame_at(used);
                self.put(w, f[0] as u16 as u32 | (f[1] as u16 as u32) << 16);
                w = w.wrapping_add(1);
                used += 1;
            }
        } else {
            // output frames come at RATE; each advances the input position by rate / RATE (16.16); between the last input frame and the next one the output is the line between them
            let step = ((self.rate as u64) << 16) / RATE as u64;
            if self.first && frames > 0 {
                self.last = frame_at(0);
                used = 1;
                self.first = false;
            }
            while RING_FRAMES - w.wrapping_sub(r) > 0 {
                // (`phase` counts past `last`: while it is a whole frame or more, move on to the next input frame)
                while self.phase >= 1 << 16 {
                    if used >= frames {
                        break;
                    }
                    self.last = frame_at(used);
                    used += 1;
                    self.phase -= 1 << 16;
                }
                if self.phase >= 1 << 16 || used >= frames {
                    break;
                }
                let (a, b) = (self.last, frame_at(used));
                let t = self.phase as i64;
                let mix = |x: i16, y: i16| ((x as i64 * ((1 << 16) - t) + y as i64 * t) >> 16) as i16;
                let f = [mix(a[0], b[0]), mix(a[1], b[1])];
                self.put(w, f[0] as u16 as u32 | (f[1] as u16 as u32) << 16);
                w = w.wrapping_add(1);
                self.phase += step as u32;
            }
        }
        if w != w0 {
            fence(Ordering::SeqCst);
            self.set(C_WRITE, w);
            self.kick();
        }
        used * ch
    }

    /// Queue all of `samples`, waiting while the ring is full (about 0.68 s ahead of the speaker at most).
    pub fn write(&mut self, samples: &[i16]) {
        let mut at = 0;
        while samples.len() - at >= self.channels as usize {
            let n = self.try_write(&samples[at..]);
            at += n;
            if n == 0 {
                self.kick();
                crate::sleep(1);
            }
        }
    }

    /// Wait until everything queued has been played.
    pub fn drain(&self) {
        while self.queued() != 0 {
            self.kick();
            crate::sleep(1);
        }
    }

    /// Throw away what is queued (for a seek, or a stop that must be quick).
    pub fn flush(&self) {
        self.set(C_FLUSH, 1);
    }

    /// This stream's volume, 0 to 100 percent (default 100).
    pub fn set_volume(&self, percent: u32) {
        let _ = crate::call(EP_SLOT, [OP_VOLUME, self.id, percent.min(100) as u64]);
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = crate::call(EP_SLOT, [OP_CLOSE, self.id, 0]);
    }
}

/// The system volume in percent (what the volume slider shows), or `None` where there is no audio.
pub fn master_volume() -> Option<u32> {
    let (st, r) = crate::call(EP_SLOT, [OP_MASTER_GET, 0, 0]);
    (st >= 0 && r[0] == 0).then_some(r[1] as u32)
}

/// Set the system volume (0 to 100 percent). True if the service took it: only SystemUI and Settings hold the control endpoint, any other program gets false.
pub fn set_master_volume(percent: u32) -> bool {
    let (st, r) = crate::call(CTL_SLOT, [OP_MASTER, percent.min(100) as u64, 0]);
    st >= 0 && r[0] == 0
}

/// What recording can fail on.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum RecordError {
    /// The user has not allowed the microphone (or the program did not declare it). `request` it first.
    Denied,
    /// The user is being asked right now: try again in a moment.
    Asking,
    /// The phone has no microphone that works, or the service is not running.
    NoMic,
    /// Another program records, or something is playing.
    Busy,
    Failed,
}

/// The microphone, open: 48 kHz mono 16-bit samples, read without waiting. Ended when dropped (or when the program ends). SystemUI shows an indicator while one is open.
pub struct Recorder {
    ring: usize,
    /// How far this reader has read (samples, never reduced).
    at: u32,
}

impl Recorder {
    /// Open the microphone. Starting it takes a moment the first time (the codec comes up).
    pub fn open() -> Result<Recorder, RecordError> {
        match crate::permissions::check(crate::permissions::Permission::Microphone) {
            crate::permissions::Answer::Allowed => {}
            crate::permissions::Answer::Asking => return Err(RecordError::Asking),
            crate::permissions::Answer::Refused => return Err(RecordError::Denied),
        }
        let (st, r) = crate::call(MIC_SLOT, [OP_REC_OPEN, 0, 0]);
        if st < 0 {
            // (no microphone endpoint: the program was not started with the user's permission, or the phone has no audio)
            return Err(RecordError::Denied);
        }
        match r[0] {
            0 => {}
            1 => return Err(RecordError::Busy),
            3 => return Err(RecordError::Denied),
            4 => return Err(RecordError::NoMic),
            _ => return Err(RecordError::Failed),
        }
        let ring = crate::map_anywhere(r[1], true);
        if ring < 0 {
            let _ = crate::call(EP_SLOT, [OP_REC_CLOSE, 0, 0]);
            return Err(RecordError::Failed);
        }
        // (one value only: a temporary Recorder would be dropped, and its drop closes the recording)
        let at = {
            // SAFETY: the control block of the ring just mapped (the service made it a page and more); aligned.
            unsafe { read_volatile(ctl(ring as usize, 0)) }
        };
        Ok(Recorder { ring: ring as usize, at })
    }

    fn word(&self, i: usize) -> u32 {
        // SAFETY: the control block of the ring mapped in `open`; aligned, volatile because the service writes it.
        unsafe { read_volatile(ctl(self.ring, i)) }
    }

    /// Whether the microphone still runs (the service stops it when it cannot go on).
    pub fn running(&self) -> bool {
        self.word(1) != 0
    }

    /// Take the samples that arrived since the last call, up to `out.len()`, without waiting; returns how many. If the program fell more than the ring behind, the oldest are lost.
    pub fn read(&mut self, out: &mut [i16]) -> usize {
        fence(Ordering::SeqCst);
        let w = self.word(0);
        let mut behind = w.wrapping_sub(self.at);
        if behind > REC_SAMPLES {
            self.at = w.wrapping_sub(REC_SAMPLES / 2);
            behind = REC_SAMPLES / 2;
        }
        let n = (behind as usize).min(out.len());
        for o in out.iter_mut().take(n) {
            let p = self.ring + DATA_OFF + (self.at % REC_SAMPLES) as usize * 2;
            // SAFETY: the index is reduced modulo the ring's samples: inside its data pages.
            *o = unsafe { read_volatile(p as *const i16) };
            self.at = self.at.wrapping_add(1);
        }
        n
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = crate::call(EP_SLOT, [OP_REC_CLOSE, 0, 0]);
    }
}

/// Whether some program is recording (the indicator asks).
pub fn recording() -> bool {
    let (st, r) = crate::call(EP_SLOT, [OP_REC_STATE, 0, 0]);
    st >= 0 && r[0] == 0 && r[1] != 0
}
