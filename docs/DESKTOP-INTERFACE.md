# Desktop interface

MetalliumOS has no desktop in its tree. A desktop environment is a separate repository that the OS image can be built with; the one that exists
is [Metallium-window-service](https://github.com/MetalliumOS/Metallium-window-service). Without one the screen task (role 13, `user/src/screen.rs`) is the built-in terminal console.

## Using one

```sh
make run-window DESKTOP=../Metallium-window-service
```

`DESKTOP` is the path of a repository that contains a crate `metallium-desktop-boot` (below). The Makefile builds that crate for
`aarch64-unknown-none-softfloat` (pointing its `metallium-driver-rt` and `metallium-gfx` git dependencies at this tree's copies), then builds the
user image with `--cfg desktop --extern metallium_desktop_boot=...`. Nothing in `Cargo.toml`, `Cargo.lock` or the kernel names the desktop:
a build without `DESKTOP` is the same as before.

## The contract

The desktop's crate `metallium-desktop-boot` exports one function:

```rust
pub fn metallium_desktop_run(display: u64, gpu: u64, input: u64, framebuffer: u64, fb_handle: usize, manager: u32, power: u64, control: u64, sessions: u64)
```

The screen task calls it instead of starting the console. It returns only when the user chose Log out; the screen task then ends the session (`LOGOUT`) and goes back to the login screen. A desktop without a Log out button (the window service has none yet) may never return. A desktop's Switch user button asks the input driver (`INPUT_SWITCH`) for the next tty. The arguments are plain integers, so the OS needs
none of the desktop's types:

| Argument | Meaning |
|---|---|
| `display` | slot of the display endpoint to receive on (the one `progmgr` hands to programs with the `window` permission) |
| `gpu` | slot of the display driver's endpoint (`GPU_INFO`, `GPU_FLUSH2`) |
| `input` | slot of the input driver's endpoint (`INPUT_POLL`, and `INPUT_WAIT`: the same, but the call waits up to `w[1]` ms, at most 1000, for an event instead of answering at once with none; the driver does nothing else meanwhile, so one client should use it) |
| `framebuffer`, `fb_handle` | slot of the scanout buffer's memory capability, and the handle to map it at (`metallium_driver_rt::mem_map`, `va`) |
| `manager` | the program manager's task id, 0 if there is none |
| `power` | slot of the power right (`R_POWER`), 0 if there is none. `POWER(slot, op, arg)`: 0 off, 1 restart, 2 restart into the boot loader (Settings' "Restart to fastboot"), 3 the "USB control" switch (the backlight is the display driver's: `GPU_BACKLIGHT`, `proto::gpu`) |
| `control` | slot of a send capability to the program manager's control endpoint (`docs/PROGRAMS.md`: `INSTALL`, `START`, `STATE`, ...), 0 if there is none: how a desktop starts programs |
| `sessions` | slot of the session service's endpoint (`programs/src/bin/sessiond.rs`), 0 if there is none. A desktop may keep the system's look there (`THEME_SET`, `THEME_GET`: the window service does), so the login screen can be drawn with it; the older per-user `LOOK` is still accepted. It is also where a desktop logs users in (below). Added 2026-12-09: a desktop built for the older contract must add the argument (it may ignore it) |

If there is no display endpoint (no program manager) the console runs instead.

### Logging in (2026-12-19)

A desktop may also log the user in itself, so the login screen and the lock screen are one (Metallium-window-service's lock screen is drawn by the window service,
`metallium-lock`). Its crate then exports a second function as well:

```rust
pub fn metallium_desktop_login(gpu: u64, input: u64, framebuffer: u64, fb_handle: usize, store: u64, sessions: u64, session: fn() -> [u64; 4], resumed: bool) -> bool
```

In the interactive boot, with a session service, the screen task calls it first (`screen::desktop_login`). `resumed` is true when the kernel built the screen task again under a session that has the screen (a crash, or a debugging build's pushed window service, `phone-push.sh window-service`): there is then no login screen, and the desktop waits for the screen task's `session` as after a login (the conductor hands the session over again). `store` and `sessions` are the data store's and the session
service's endpoints (*The data volume's lock* below; `programs/src/bin/sessiond.rs`). From then on the desktop has the screen whatever the data volume is: a locked
volume's passphrase is its to ask for (`LFS_UNLOCK` to `store`; the session service is a program, which starts only once the volume is open, so it must not be called
before), a damaged one it says is damaged and goes no further, and with no account yet it makes the first (the administrator) itself. Nothing is behind it: there is no
other login screen. It returns `false` at once, having started nothing, only where `sessions` is 0 (an image without a desktop starts no session service, nor do the
conductor's test modes): the screen task's plain prompt then asks for a locked volume's passphrase, and the console starts with no login. Otherwise it shows its login screen and logs the user in with the session service (`BEGIN` with the login action, then the passphrase; the screen task is the one that logged the session in). Then it calls `session`, the screen task's: that waits for the conductor to hand the console the session (`INFO_CONSOLE`), makes the session's display endpoint and
gives its manager a send copy, as for `metallium_desktop_run`, and returns `[display, manager, power, control]` with the same meanings as there. The desktop goes on with them,
on the same screen, and does not return.

The consoles of the other ttys (role 22) call it too, when the conductor asks them for a login screen (`INFO_LOGIN`): each user's session has a tty of its own, with the same
window service and lock screen on that tty's buffer (drawn by the CPU: only tty 0 has the second buffer the GPU's scenes need). Switch user, on the lock and login screens
where somebody has a session, is the input driver's `INPUT_SWITCH` with a target: from a session's lock screen, a tty nobody is logged in at (`INPUT_TTYS` gives each tty's
task, the session service's `FROM` whether a session was logged in there); from a login screen, back to the tty that was in front before (`SWITCH_BACK`). The one left
stays locked behind. The session service lets a user have one session: a login of somebody who has one brings that user's screen (its lock screen) to the front.

### The data volume's lock

The data store's calls (`libs/metallium-driver-rt/src/proto.rs`, `volume`), on `store`:
* `call(store, [LFS_STATUS, 0, 0])` -> `[state, flags, 0]`; `state`: 0 plain, 1 locked, 2 unlocked, 3 damaged; `flags`: bit 0 a passphrase opens it, bit 1 the machine's own secret opens it.
* `LFS_UNLOCK`: the passphrase (at most 128 bytes) in chunks of 16: `w[0] = LFS_UNLOCK | total_len << 8 | offset << 24`, `w[1]`, `w[2]` the 16 bytes at `offset` (zero padded).
  The reply is `MORE` (4) until the last chunk, then 0 (unlocked), 1 (wrong), 2 (not locked) or 5 (malformed). A wrong passphrase costs the PBKDF2 time; nothing limits the
  tries, so the login screen adds its own delay.
* `LFS_SET_PASSPHRASE`: the same chunks, on an unlocked encrypted volume: sets or changes the volume's passphrase.

The passphrase must not be written anywhere, and the copy is zeroed after the last chunk. The file system does not serve until the volume is open, so before then the
login screen has no `/data` or `/system` to read: it draws what it has built in.

Notes for a desktop's author:
- The screen task is a boot task: the kernel refuses fixed mapping addresses. A crate that has its own copy of `metallium-driver-rt` (the usual case)
  must call `metallium_driver_rt::auto_maps()` first, because that copy has its own statics.
- The desktop crate is built with `-C relocation-model=pic -Zembed-metadata=yes` and fat LTO so the user image's own LTO can use it.

## The desktop's programs

A desktop brings its programs as packages, installed by default (the window service brings `systemui`, `start`, Settings, a picker, the `uikit` toolkit image and its apps):

- The desktop repository has an `os/` directory: a Cargo workspace of `no_std` programs (`os/src/bin/<program>.rs`, using the `metallium-programs` crate),
  `os/packages/<id>.manifest` for each package (with its resources, an app's icon among them, in `os/packages/<id>.res/`), and `os/defaults`.
- `make disk DESKTOP=<path>` builds them as position-independent programs (`METALLIUM_OS_DIR` names this checkout, for the linker script), and
  `tools/mkmap.py` signs the packages with the dev key and puts them in `/system/usr/programs` (`METALLIUM_EXTRA_PACKAGES`).
- `os/share/*` (optional) are data files such as wallpapers: they appear as `/system/usr/share/desktop/<name>` in the system image, readable by programs with `permission = files`. (Keep big data out of the program binaries: the program manager reads a whole package into memory to start it.)
- `os/defaults` becomes `/system/etc/program-defaults`: one program id a line, `id autostart` to start it too. The program manager installs each
  on first start (a note in `/data/programs`, not a copy) and starts the `autostart` ones. A default program the user uninstalls stays uninstalled
  (a `.gone` note).
- A desktop program that starts other programs (a command-line shell, say) declares `permission = spawn` (`docs/PROGRAMS.md`, *Starting programs*). The screen task's own
  capabilities beyond the arguments above (its spawn capability, VFS session, endpoint factory) are the console's and are **not** part of this contract.
- The manifest key `role = desktop` is optional (the window service's `systemui` has it; `start` has `role = launcher`, Settings `role = settings`, the picker `role = picker`). A package
  with `role = desktop` implies `permission = shell`, and the manager tells the compositor (`MGR_SET_ROLE`) once the program has started; the compositor takes requests
  for that role only from the manager.
- `make desktop-programs` also builds and adds, when their repositories and the `metallium` std toolchain are there, the `std` apps of Metallium-std and the Indigo browser.

## Touch (2026-12-06)

An input driver reports a finger as `TOUCH` words (kind 6, `proto::input::ev::TOUCH`; 5 is `FRONT`; `libs/metallium-input/src/driver.rs`, `touch_word`): one word per contact that changed. `code` = contact id (bits 0..3, 1..15; 0 is the mouse) | phase << 4 (0 down, 1 move, 2 up, 3 cancel) | pressure << 8; `value` = `x | y << 16`, each 0..32767 of the device's range, as for `MOVE`. The translator keeps which contacts are down and turns the words into `Event::Pointer` with `kind = Touch`, `id` = the contact, a `Down` that holds the left button, and `Cancel` (no `Up`) when the device takes a contact back; a move or an end for a contact that never went down is dropped. Gestures (tap, long press, pan, fling, pinch of two contacts) are the desktop's, through `Recognizer`. The input driver (`user/src/kbd.rs`) produces them from a virtio multitouch device (the Linux slot protocol: `ABS_MT_SLOT`, `ABS_MT_TRACKING_ID`, `ABS_MT_POSITION_X/Y`, `ABS_MT_PRESSURE`; a device is a touch device if it has `ABS_MT_SLOT`, and then reports no pointer): up to 10 fingers, contact id = slot + 1; a down is sent at the end of the frame (so it has its position), a repeated tracking id is the same finger, and a finger's moves not yet taken are replaced by its newest. Bit 9 of `INPUT_POLL`'s first reply word says a touch device is present (bit 8: a pointer is). `make touch-test` checks it under QEMU (a `virtio-multitouch-pci` device instead of the tablet, two fingers through QMP, the events a client gets from `INPUT_WAIT`). Not done: the USB path (`xhci.rs`) reports only pointers, a tty switch does not cancel fingers that are down, and nothing has been tried on a real touch controller.


## Updating a driver on a running machine (debugging builds)

The same push replaces a driver's code: `ROLE_IMAGE` takes the console (13), GPU (12), touch (14), Wi-Fi network (18), netd (19), audio (20), power (24), modem (25) and camera (28) roles, never storage. The driver's task is ended and built again from the pushed `user.elf`; a task of that role uses the pushed code until the next boot, and goes back to the booted code if the pushed one keeps failing. The driver starts again over hardware the old one left running and without what it was told at boot: each driver has to cope with that (the phone's cases are in its overlay's `HARDWARE-NOTES.md`, *Restarting a driver*). The kernel itself cannot be replaced this way.

## Updating the window service on a running machine (debugging builds)

A platform whose `platform::DEV_ROLE_IMAGES` is true (a board's push builds; never a build that is given to anyone) can replace the code of the screen task (role 13, which runs the window service) without a new boot:

* `ROLE_IMAGE(admin slot, 13, address, length)` (`kernel/src/syscall.rs`, `task::set_role_image`) takes a position-independent boot image (`user/build/user.elf`, as the loader accepts it) from the caller's memory and keeps it in kernel frames (the newest two); `task::build` uses it instead of the image in the boot image whenever it builds role 13. It needs an `Admin` capability with `R_KILL`: the conductor holds that right only in such a build, and the copies it hands on never carry it.
* The conductor takes the image from the push buffer (`DevPush`, kind `MIMG`, id `console`), calls `ROLE_IMAGE` and then `KILL_ROLE` 13; the kernel builds the console again from the new image.
* A console built again under a session that has the screen (the kernel's restart count for its task is not 0: a crash, or a push) tells `metallium_desktop_login` `resumed`: no login screen. The conductor notices the restart count, hands the session over as after a login (`INFO_CONSOLE`), and has the session's manager start `systemui` and `start` again (they hold the old display endpoint, which went with the old console) and stop the apps.
* Host side: `scripts/phone-push.sh window-service` in the phone's overlay repository builds only the user image (`gui-image.sh --user-only`) and pushes it (`usb-push.py console user.elf --image`). Only role 13's code changes: the other roles keep the code the machine booted with, so this is for changes inside the window service. Do not push while the modem is loading after a flash. A known problem: after such a push Settings' USB switches say "Not available" until a restart.
