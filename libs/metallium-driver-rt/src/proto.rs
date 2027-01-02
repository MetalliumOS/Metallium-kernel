//! The protocols between drivers and their clients: request numbers, reply layouts and the constants a client needs to talk to a driver. A driver and its
//! clients (the console, the shell, `netd`) both depend on this, so neither has to include the other. (Test-only requests are marked as such.)

/// The block driver (role 4).
pub mod blk {
    pub const BLK_READ: u64 = 20;
    pub const BLK_WRITE: u64 = 21;
    pub const BLK_CRASH: u64 = 22;
    /// Ask the block driver for the disk size in sectors.
    pub const BLK_INFO: u64 = 24;
    /// Test only: submit a request without notifying the device, so it never answers.
    pub const BLK_STALL: u64 = 25;
    /// The block driver gives a command this long before declaring the device dead (5 s).
    pub const BLK_WATCHDOG_TICKS: u64 = 500;
    /// Test only: a driver that points its device's DMA at memory it was never granted.
    pub const BLK_EVIL: u64 = 23;
    /// "I put requests in my ring": a plain message (no reply), sent only when the ring said the driver was about to sleep. See `dring` and docs/DRIVER-PLAN.md.
    pub const BLK_KICK: u64 = 26;
    /// A call: "I am a ring client of protocol version `w1`; make sure you have my rings, and tell me who you are." Reply: 0, the driver's instance (a number that is
    /// new every time the driver starts), the driver's protocol version. A client that sees the instance change knows the driver was restarted and that what it had
    /// taken but not completed is lost (stage 4). A client of another version is answered `ATTACH_VERSION`, no instance and the driver's version, and gets no rings.
    pub const BLK_ATTACH: u64 = 27;
    /// The version of the block protocol (the calls and ring ops of this module, the entry fields' meaning, the 17-page client buffer): bumped when any of them
    /// changes in a way an older client or driver would misread. The ring format has a version of its own in the ring's header (`dring::VERSION`).
    pub const VERSION: u32 = 2;
    /// The status of a `BLK_ATTACH` refused for a different protocol version.
    pub const ATTACH_VERSION: u64 = 2;
    /// Test only, from the test conductor: the driver crashes as soon as it has requests from a ring in flight.
    pub const BLK_CRASH_ARM: u64 = 28;

    /// The ring class of the block driver (`dring::init`'s `class`).
    pub const RING_CLASS: u16 = 1;
    /// Ring operations (`Entry::op`): `arg` = the first sector (absolute), `offset` and `len` = where in the client's 64 KiB data area (handle 0) and how many bytes,
    /// a multiple of 512. A read fills the area, a write sends it.
    /// `Entry::flags` of a request from the test conductor only: the driver hides it from the device, which then never answers (the ring twin of `BLK_STALL`).
    pub const FLAG_TEST_STALL: u16 = 0x7E57;
    pub const OP_READ: u16 = 1;
    pub const OP_WRITE: u16 = 2;
    /// Make every write that has been *completed* durable before this one completes (version 2; docs/DRIVER-PLAN.md, "Flush"). `arg`, `offset` and `len` are 0. A disk that has no
    /// write cache (the driver did not get `VIRTIO_BLK_F_FLUSH`) is durable at every write, and answers at once.
    pub const OP_FLUSH: u16 = 3;
    /// The client's data area: 16 pages, then the ring's page.
    pub const DATA_BYTES: u32 = 16 * 4096;

}

/// The status a `*_HELLO` call answers when the client speaks another version of the protocol than the driver (the driver's own comes in the second word).
pub const HELLO_VERSION: u64 = 2;

/// The display driver (role 12).
pub mod gpu {

    /// Present a rectangle: w1 = x | y << 16 | w << 32 | h << 48.
    pub const GPU_FLUSH: u64 = 30;
    /// Test only: a driver whose device is made to read memory outside its grant.
    pub const GPU_EVIL: u64 = 31;
    /// Ask for (scanout width | height << 32, whether the host reports the display enabled).
    pub const GPU_INFO: u64 = 32;
    /// Test only: send a command without notifying the device, so it never answers.
    pub const GPU_STALL: u64 = 33;
    /// Present up to two rectangles in one call: w1 and w2 are each `x | y << 16 | w << 32 | h << 48`; a zero rectangle is skipped.
    /// Both are copied to the host, then one flush covers the pair. Replies 0, or 1 if a rectangle is outside the screen.
    pub const GPU_FLUSH2: u64 = 34;
    /// Which tty's buffer a present (`GPU_FLUSH`, `GPU_FLUSH2`) is for: put `buffer << 8` in w0 next to the op (0 is the first framebuffer, the one the machine boots with; a driver with
    /// fewer buffers refuses a number it does not have). A buffer that is not on the screen is copied to the host but not shown: it is whole when its tty comes to the front.
    pub const BUFFER_SHIFT: u64 = 8;
    /// Show buffer w1 (the tty in front): `GPU_SCANOUT`. Only the input driver (which sees Ctrl+Alt+F1..F12 first) and the test conductor may ask; anyone else gets 2.
    /// Replies 0, 1 for a buffer that does not exist, 2 for a refused caller.
    pub const GPU_SCANOUT: u64 = 35;
    /// Which buffer is on the screen: reply [buffer, number of buffers, the resource tty 0 shows: 1, or 13 after a `GPU_FLIP` to `BACK_BUFFER`]. `GPU_INFO`'s third word is the number of buffers too.
    pub const GPU_ACTIVE: u64 = 36;
    /// Bind a task to a tty's buffer: w1 = the task, w2 = the buffer (or `BIND_NONE` to free the entry). Only the conductor may. Every present from a bound task goes to its buffer whatever
    /// the call names, so a session's console cannot draw on another tty. Replies 0, or 1 for a refused caller, a buffer that does not exist, or no room (8 tasks). The entry outlives
    /// the task (ids are reused): whoever binds frees it when the task is gone.
    pub const GPU_BIND: u64 = 37;
    /// A call: "I speak version `w1` of the display protocol." Reply: 0, the driver's version, 0; or `HELLO_VERSION`, the driver's version, 0 for another (a client that
    /// gets it must not use the driver). Answered whoever asks, on any tty.
    pub const GPU_HELLO: u64 = 38;
    /// Give the driver a fence to signal when a presented frame has reached the host (docs/DRIVER-PLAN.md, stage 7b): the caller first puts a copy of the fence
    /// with only the signal right in the driver's table (`CAP_GRANT`, first free slot) and passes that slot as w1. Replies 0, 1 for a slot that is not a fence it may
    /// raise, 2 for a caller that is not the test conductor or a console (roles 13 and 22). One fence at a time: asking again replaces it. A driver that is restarted has none.
    pub const GPU_FENCE: u64 = 39;
    /// In w0 of `GPU_FLUSH2`: the driver answers as soon as it has checked the rectangles and then does the copying, and raises the fence to the frame's number when done.
    /// Reply `[0, n, 0]`, `n` >= 1 the frame's number (the fence reaches `n` when this present is on the host; frames are numbered 1, 2, ... by this driver, one per async present
    /// whatever its caller). Without a fence the flag is ignored: the call is answered when the work is done, with `n` = 0, so a caller can tell. The caller must not draw
    /// into the buffer until the fence has reached `n`: the driver is still reading it.
    pub const PRESENT_ASYNC: u64 = 1 << 16;
    /// Two buffers for tty 0, for a compositor that draws one frame while the host copies the last (docs/DRIVER-PLAN.md, stage 7c). Buffer 0 is the one every client of tty 0 knows; `BACK_BUFFER`
    /// is its twin, which only the desktop's screen task (and the conductor) is given. `GPU_FLIP`: w0 = op | buffer drawn in << 8 | `PRESENT_ASYNC` | the driver's generation << 32; w1, w2 = up to two rectangles
    /// as in `GPU_FLUSH2`. The driver copies the rectangles of that buffer to the host and shows it (when tty 0 is in front), whichever buffer was on the screen before. Replies `[0, n, 0]` as an async
    /// present does (n = 0 when answered when done), 1 for a buffer or rectangle it does not have, 2 for a refused caller, 4 `[4, generation, 0]` when the caller's generation is not this driver's: the
    /// driver was restarted (or the caller has never asked; pass 0), the twin's contents on the host are gone, and the caller must copy the whole picture to the buffer it draws in and send the whole
    /// screen. Another client's `GPU_FLUSH`/`GPU_FLUSH2` of buffer 0 takes the screen back to buffer 0 first (a console after the desktop ended).
    pub const GPU_FLIP: u64 = 40;
    pub const BACK_BUFFER: u64 = 12;
    /// Fill a rectangle of a buffer with one colour, drawn by the GPU where the machine has one: w0 = op | buffer << 8 (0, or `BACK_BUFFER`'s number 4 for tty 0's twin), w1 = the rectangle as in
    /// `GPU_FLUSH2`, w2 = the colour 0xAARRGGBB. Replies 0 when it is filled (the buffer holds the colour and the CPU may read or draw on it at once), 2 when this rectangle is not acceptable (outside the screen or empty: the client
    /// fills it itself and may offer the next one), 1 when the driver cannot at all (no GPU, a buffer the GPU does not reach, or the GPU did not finish): the client then fills it itself and stops offering. Like every present it affects the buffer only; `GPU_FLUSH` shows it. An older driver
    /// answers an unknown op with 1 too.
    pub const GPU_FILL: u64 = 41;
    /// Set the screen's backlight: w1 = percent (0..=100). Only the desktop's screen task (role 13) may (replies 2). Replies 0 when it is set, 1 where the machine has no backlight the
    /// display driver can set (or the panel did not take the command; an older driver answers an unknown op with 1 too), 3 for a level above 100.
    pub const GPU_BACKLIGHT: u64 = 42;
    /// How a 3D drawing op combines its pixels with what the buffer holds (bits 16..24 of w0 for `GPU_BLEND_FILL` and `GPU_TRIANGLE`, 24..32 for `GPU_BLIT`): `BLEND_REPLACE` writes them as they are (alpha too),
    /// `BLEND_OVER` mixes by their own alpha (straight, not premultiplied: colour = src * a + dst * (1 - a); alpha likewise), `BLEND_PREMULTIPLIED` is the same for colours already multiplied by alpha.
    pub const BLEND_REPLACE: u64 = 0;
    pub const BLEND_OVER: u64 = 1;
    pub const BLEND_PREMULTIPLIED: u64 = 2;
    /// A rectangle filled by the 3D pipeline, so it can be blended: w0 = op | buffer << 8 | mode << 16, w1 = the rectangle as in `GPU_FLUSH2`, w2 = the colour 0xAARRGGBB (straight alpha). Replies as `GPU_FILL`
    /// (0 done and the CPU may use the buffer at once, 2 this rectangle is not acceptable, 1 the driver cannot: no GPU, no 3D pipeline in this build, a buffer it does not reach, or the GPU did not finish).
    pub const GPU_BLEND_FILL: u64 = 43;
    /// A rectangle copied by the 3D pipeline (a textured rectangle), so it can be blended: w0 = op | destination buffer << 8 | source buffer << 16 | mode << 24, w1 = the destination rectangle, w2 = the
    /// source's corner `x | y << 16`. The source rectangle has the destination's size. A task bound to a tty reads from its own buffer whatever it names. Overlapping rectangles of one buffer are refused (2).
    /// Replies as `GPU_FILL`.
    pub const GPU_BLIT: u64 = 44;
    /// A triangle of one colour: w0 = op | buffer << 8 | mode << 16, w1 = corners 0 and 1, w2 = corner 2 | colour << 32 (0xAARRGGBB, straight alpha). A corner is `x | y << 16` in sixteenths of a pixel
    /// (a pixel's centre is at 8): `x` up to 1080 * 16, `y` from 8 to 2340 * 16. A pixel is drawn when its centre is inside (the edges follow the GPU's top-left rule). Replies as `GPU_FILL`;
    /// 2 for a corner outside the screen.
    pub const GPU_TRIANGLE: u64 = 45;
    /// A glass pane drawn by the GPU over the pixels already in a rectangle of a buffer (its backdrop, which the client wrote there): the driver blurs the rectangle, draws the middle from the blurred picture, a rim
    /// from the sharp one with its places moved by `refract`, and the tint over it, all inside the rectangle. w0 = op | buffer << 8 | blur << 16 (pixels, 3..=255) | radius << 24 (pixels), w1 = the rectangle as in
    /// `GPU_FLUSH2` (at least 8 x 8, at most 2700000 pixels), w2 = tint 0xAARRGGBB (the alpha is how much of it covers; the tint's own colour is the low 24 bits) | refract (signed byte) << 32 | edge (byte, pixels) << 40.
    /// No colour fringe, bright rim line or sharp-to-blurred fade (a client that wants them draws the pane itself). Replies as `GPU_FILL`: 0 done (the buffer holds the pane and the CPU may read it at once),
    /// 2 not acceptable, 1 the driver cannot (no GPU, a pane too big for its picture memory, or the GPU did not finish).
    pub const GPU_GLASS: u64 = 46;
    /// Keep finished pictures on the GPU (up to 7, in numbered slots) and draw parts of them later. `w0` = op | buffer << 8 | sub-op << 16 | slot << 24; `w1` = a rectangle (x, y, w, h as 16-bit fields).
    /// Sub-op 0: the rectangle of the buffer (at most 2700000 pixels) is kept in the slot, replacing what it held. Sub-op 1: the rectangle `w1` of the screen is drawn onto the buffer from the slot's picture,
    /// from the place `w2` (sx | sy << 16, picture coordinates), replacing what is there, or with bit 32 of `w0` set blended over it (the picture's top byte is its alpha, premultiplied). Sub-op 2: slot `w0 >> 40 & 0xFF`'s picture (one of the whole screen) is drawn onto the rectangle from the same place, then the slot's picture is blended
    /// over it as in sub-op 1, in one call. Replies as `GPU_GLASS`, and 3: done, but keeping a picture of another size than the slot's made the GPU drop the other slots' pictures.
    pub const GPU_LAYER: u64 = 47;
    /// From the screen task (role 13): copy a quarter-size picture of what the screen shows (every 4th pixel of every 4th row, `0x00RRGGBB`, `W / 4` x `H / 4`) into the snapshot memory the
    /// kernel shares with it (slot 28 of the driver, slot 20 of the screen task), from the driver's cached view of the scanned-out buffer, where reading it from the compositor's own
    /// write-combining mapping costs 40 ms. Replies `[0, W / 4 | H / 4 << 32, 0]`; 2 not the screen task, 1 the driver has no snapshot memory (or the screen is not 32 bits a pixel).
    pub const GPU_SNAPSHOT: u64 = 50;
    /// The version of this module's protocol: bumped when an op or a field changes meaning in a way an older client or driver would misread. (`GPU_FENCE` and `PRESENT_ASYNC` are
    /// additions that an older driver answers as an unknown op or ignores: a client finds out from the reply, so the version did not change.)
    pub const VERSION: u32 = 1;
    pub const BIND_NONE: u64 = 0xFF;
}

/// The data volume's lock (the data store server, role 6; the login screen and the other system tasks that hold its endpoint send these). Nothing else about the
/// volume can be asked while it is locked: every file call is answered with `LOCKED`.
pub mod volume {
    /// Ask how the volume is: reply = [state, flags, 0]. `state`: see `state`. `flags`: bit 0 a passphrase opens it, bit 1 the machine's own secret opens it.
    pub const LFS_STATUS: u64 = 120;
    /// Unlock with a passphrase, sent in chunks of 16 bytes: `w[0]` = `LFS_UNLOCK | total length << 8 | offset << 24`, `w[1]`, `w[2]` = the 16 bytes at `offset`
    /// (zero padded). Reply `[result, 0, 0]`: 0 unlocked, `MORE` send the next chunk, 1 wrong passphrase, 2 not locked, 5 malformed. At most 128 bytes.
    pub const LFS_UNLOCK: u64 = 121;
    /// Set (or change) the passphrase of an unlocked encrypted volume, in the same chunks. Reply 0 done, `MORE`, 2 the volume is not encrypted and unlocked, 5 malformed.
    pub const LFS_SET_PASSPHRASE: u64 = 122;
    /// Per-user encryption domains (`docs/ENCRYPTION.md`): domain `d` (1..=63) holds the blocks of the files whose inode numbers carry `d` in bits 24..29. Every call is
    /// `w[0] = op | d << 8 | total length << 16 | offset << 32 | kind << 48`, with a secret in chunks of 16 bytes in `w[1]`, `w[2]` as for `LFS_UNLOCK`.
    /// CREATE a domain (secret: its passphrase): the reply of the last chunk is `[0, recovery key (16 bytes in w1 and w2)]`: shown to the user once, never stored.
    pub const LFS_DOMAIN_CREATE: u64 = 123;
    /// UNLOCK with `kind` 1 (the passphrase) or 3 (the 16 recovery-key bytes): `[0]` open, `[1]` wrong, `[3]` there is no such domain.
    pub const LFS_DOMAIN_UNLOCK: u64 = 124;
    /// LOCK: the store forgets the domain's key at once (its blocks cannot be read or written until it is unlocked again). Reply `[0]`.
    pub const LFS_DOMAIN_LOCK: u64 = 125;
    /// STATUS -> `[state, flags, 0]`: 0 no such domain, 1 locked, 2 open; flags: bit 0 a passphrase slot, bit 1 a recovery slot.
    pub const LFS_DOMAIN_STATUS: u64 = 126;
    /// SET the passphrase of an open domain (the secret: the new passphrase): replaces the passphrase slot, keeps the recovery slot.
    pub const LFS_DOMAIN_SET_PASSPHRASE: u64 = 127;
    /// REMOVE a domain (no secret): its key is forgotten and its header block deleted, so that nothing sealed under it can ever be read again and the number can be
    /// given to a new domain. The caller deletes the domain's files (their blocks) itself. Reply `[0]` (also when there was none), `[5]` the store could not write.
    pub const LFS_DOMAIN_REMOVE: u64 = 128;
    /// Reply of a file call while the volume is locked or damaged.
    pub const LOCKED: u64 = 10;
    pub const MORE: u64 = 4;
    pub mod state {
        /// Not encrypted (a volume made before encryption existed, or by a machine that has no secret).
        pub const PLAIN: u64 = 0;
        pub const LOCKED: u64 = 1;
        pub const UNLOCKED: u64 = 2;
        /// Encrypted, but the store could not be read (a damaged volume is never formatted over).
        pub const DAMAGED: u64 = 3;
    }
}

/// The input driver (role 14): keyboard and pointer.
pub mod input {
    /// Ask for pending characters: reply = [count, bytes 0..8 packed little-endian, bytes 8..16].
    pub const KBD_POLL: u64 = 70;
    /// Ask for pending input events (keys as the device numbers them, pointer position, buttons, wheel):
    /// reply = [count | 1 << 8 if the machine has a pointer, event, event], at most two events of eight bytes (see `Event`).
    pub const INPUT_POLL: u64 = 71;
    /// Like `INPUT_POLL`, but if there is no event yet the call waits for one: `w[1]` = the longest wait in milliseconds (at most 1000; 0 = do not wait).
    /// The reply is the same; no events means the time ran out. The driver does nothing else while it waits (so one client should use it, and a
    /// `KBD_POLL` from another waits its turn).
    pub const INPUT_WAIT: u64 = 72;
    /// Say which tty a task's input belongs to: `w[1]` = the task, `w[2]` = the tty (0..11). Only the conductor (task 0) may; the session service's registration is to come. A task
    /// nobody assigned is on tty 0. Replies 0, or 1 for a refused caller or a bad number.
    pub const INPUT_ASSIGN: u64 = 73;
    /// Which tty is in front (the driver switches on Ctrl+Alt+F1..F12 and tells the display driver): reply [tty, 0, 0].
    pub const INPUT_ACTIVE: u64 = 74;
    /// Bring another tty that has a screen to the front (what Ctrl+Alt+F<n> does, for a desktop's "switch user" button). Only a task of the tty in front may ask. `w1`: 0 the next
    /// one (in order, wrapping), 1 + n tty n, `SWITCH_BACK` the one that was in front before this one. Reply [0, tty, 0] when it switched, [1, 0, 0] when there is nowhere to go.
    pub const INPUT_SWITCH: u64 = 75;
    /// `INPUT_SWITCH`'s `w1`: back to the tty that was in front before.
    pub const SWITCH_BACK: u64 = 0x100;
    /// Which task each tty belongs to (whose input it is; tty 0: the screen task's): reply three words of four 16-bit task ids each, tty n at bits 16 * (n % 4) of word n / 4
    /// (`0xFFFF` none). Anyone may ask. Added without a version change: a driver that does not know it answers all zeros (read as none).
    pub const INPUT_TTYS: u64 = 79;
    /// A call: "I speak version `w1` of the input protocol." Reply as `gpu::GPU_HELLO`; answered whoever asks, on any tty.
    pub const INPUT_HELLO: u64 = 76;
    /// The battery and the charger, as the machine's input driver knows them (the driver of a machine with a battery answers; any task on any tty may ask, the answer is the
    /// driver's cached reading, at most a few seconds old). Reply `[w0, w1, w2]`:
    /// * `w0`: bit 0 = a battery is reported (0: all the rest is zero), bit 1 = an external supply (USB) is plugged in, bits 4..7 = `power::*` state, bits 8..15 = charge percent
    ///   (0..=100), bits 16..18 = the charger's own stage (0 trickle, 1 pre, 2 fast, 3 full-on, 4 taper, 5 terminated, 6 inhibited, 7 disabled);
    /// * `w1`: bits 0..15 = battery millivolts, bits 16..31 = milliamps as a signed 16-bit number (positive: into the battery);
    /// * `w2`: bits 0..15 = temperature in tenths of a degree Celsius (signed), bits 16..31 = the gauge's own flag word.
    /// Added without a version change: a driver that does not know the op answers like for any unknown op.
    pub const POWER_STATUS: u64 = 77;
    /// Vibrate the machine's vibration motor (a phone's haptics): `w1` = how long in milliseconds (0 stops it; the hardware's longest run is about four seconds), `w2` = strength in percent (1..=100). Reply `[status, played_ms, 0]`: status 0 done (`played_ms` what it will play), 1 this machine has no vibration motor or it did
    /// not answer, 3 a bad argument. Any task may ask (a driver's rate limit is the driver's). Added without a version change, like `POWER_STATUS`.
    pub const VIBRATE: u64 = 78;
    /// A clock of the machine that keeps counting while the machine is off, but cannot be set to the time of day (a phone's power chip has one, fed by the
    /// battery): how far it has counted. Reply `[has, seconds, 0]`: `has` 1 if the driver has such a clock and it runs, 0 if not (the rest is zero). Whoever keeps
    /// the time adds what it remembers of the difference (the time of day was `seconds` + that much when the network last told it), and so knows the time at the
    /// next start before any network does. Any task may ask. Added without a version change, like `POWER_STATUS`: a driver that does not know it answers zeros.
    pub const CLOCK_COUNTER: u64 = 80;
    /// Values of the state field of `POWER_STATUS`.
    pub mod power {
        pub const UNKNOWN: u64 = 0;
        pub const CHARGING: u64 = 1;
        pub const NOT_CHARGING: u64 = 2;
        pub const FULL: u64 = 3;
        pub const DISCHARGING: u64 = 4;
    }
    /// The version of this module's protocol (the ops above and the event layout).
    pub const VERSION: u32 = 1;

    /// An input event, packed in a word: `kind` (low byte), `code` (next 16 bits), `value` (high 32 bits).
    pub mod ev {
        /// `code` = key number (the device's numbering: the PC/AT set-1 numbers of the main block, 0x110.. for mouse buttons),
        /// `value` = 1 pressed, 0 released, 2 auto-repeat.
        pub const KEY: u64 = 1;
        /// The pointer's absolute position, `value` = x | y << 16, each 0..=32767 of the device's range.
        pub const MOVE: u64 = 2;
        /// A pointer button, `code` = 1 left, 2 right, 3 middle, 4.. others; `value` = 1 pressed, 0 released.
        pub const BUTTON: u64 = 3;
        /// The wheel, `value` = signed clicks (positive = away from the user).
        pub const WHEEL: u64 = 4;
        /// Your tty has come to the front (`value` = the tty): repaint and present again. Sent to the tty's queue when it is switched to.
        pub const FRONT: u64 = 5;
        /// One finger's change (`libs/metallium-input`, `touch_word`): `code` = contact id (bits 0..3) | phase << 4 (0 down, 1 move, 2 up, 3 cancel) | pressure << 8,
        /// `value` = x | y << 16 as for `MOVE`. No driver sends it yet.
        pub const TOUCH: u64 = 6;
        pub fn pack(kind: u64, code: u16, value: i32) -> u64 {
            kind | (code as u64) << 8 | (value as u32 as u64) << 32
        }
    }

    // special characters the driver reports
    pub const K_BACKSPACE: u8 = 0x08;
    pub const K_UP: u8 = 0x80;
    pub const K_DOWN: u8 = 0x81;
    pub const K_LEFT: u8 = 0x82;
    pub const K_RIGHT: u8 = 0x83;
    pub const K_HOME: u8 = 0x84;
    pub const K_END: u8 = 0x85;
    pub const K_PGUP: u8 = 0x86;
    pub const K_PGDN: u8 = 0x87;
    pub const K_DELETE: u8 = 0x88;
    /// Ctrl+Alt+Delete or Ctrl+Shift+Escape: the "attention" key; the console shows the task manager instead of passing it to a window.
    pub const K_ATTENTION: u8 = 0x90;
}

