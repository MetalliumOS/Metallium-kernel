# Desktop interface

Metallium-OS has no desktop in its tree. A desktop environment is a separate repository that the OS image can be built with; the one that exists
is [Eclipse-shell](https://github.com/MetalliumOS/Eclipse-shell). Without one the screen task (role 13, `user/src/screen.rs`) is the built-in terminal console.

## Using one

```sh
make run-window DESKTOP=../Eclipse-shell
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

The screen task calls it instead of starting the console. It returns only when the user chose Log out (Eclipse-shell has that button); the screen task then ends the session (`LOGOUT`) and goes back to the greeter. A desktop without a Log out button may never return (declare it `-> !`). A desktop's Switch user button asks the input driver (`INPUT_SWITCH`) for the next tty. The arguments are plain integers, so the OS needs
none of the desktop's types:

| Argument | Meaning |
|---|---|
| `display` | slot of the display endpoint to receive on (the one `progmgr` hands to programs with the `window` permission) |
| `gpu` | slot of the display driver's endpoint (`GPU_INFO`, `GPU_FLUSH2`) |
| `input` | slot of the input driver's endpoint (`INPUT_POLL`, and `INPUT_WAIT`: the same, but the call waits up to `w[1]` ms, at most 1000, for an event instead of answering at once with none; the driver does nothing else meanwhile, so one client should use it) |
| `framebuffer`, `fb_handle` | slot of the scanout buffer's memory capability, and the handle to map it at (`metallium_driver_rt::mem_map`, `va`) |
| `manager` | the program manager's task id, 0 if there is none |
| `power` | slot of the power right (`R_POWER`), 0 if there is none |
| `control` | slot of a send capability to the program manager's control endpoint (`docs/PROGRAMS.md`: `INSTALL`, `START`, `STATE`, ...), 0 if there is none: how a desktop starts programs |
| `sessions` | slot of the session service's endpoint (`programs/src/bin/sessiond.rs`), 0 if there is none. A desktop may send it `LOOK` (the user's accent, theme, text size and high contrast in one word, eclipse-proto `setting::pack_look`) when they change, so the login screen can be drawn the way the last user had it; nothing else is expected of it. Added 2026-12-09: a desktop built for the older contract must add the argument (it may ignore it) |

If there is no display endpoint (no program manager) the console runs instead.

Notes for a desktop's author:
- The screen task is a boot task: the kernel refuses fixed mapping addresses. A crate that has its own copy of `metallium-driver-rt` (the usual case)
  must call `metallium_driver_rt::auto_maps()` first, because that copy has its own statics.
- The desktop crate is built with `-C relocation-model=pic -Zembed-metadata=yes` and fat LTO so the user image's own LTO can use it.

## The desktop's programs

A desktop brings its programs as packages, installed by default (Eclipse-shell brings Settings, Files, Terminal and Welcome):

- The desktop repository has an `os/` directory: a Cargo workspace of `no_std` programs (`os/src/bin/<program>.rs`, using the `metallium-programs` crate),
  `os/packages/<id>.manifest` for each package, and `os/defaults`.
- `make disk DESKTOP=<path>` builds them as position-independent programs (`METALLIUM_OS_DIR` names this checkout, for the linker script), and
  `tools/mkmap.py` signs the packages with the dev key and puts them in `/system/usr/programs` (`METALLIUM_EXTRA_PACKAGES`).
- `os/defaults` becomes `/system/etc/program-defaults`: one program id a line, `id autostart` to start it too. The program manager installs each
  on first start (a note in `/data/programs`, not a copy) and starts the `autostart` ones. A default program the user uninstalls stays uninstalled
  (a `.gone` note).
- A desktop program that starts other programs (a command-line shell, say) declares `permission = spawn` (`docs/PROGRAMS.md`, *Starting programs*). The screen task's own
  capabilities beyond the arguments above (its spawn capability, VFS session, endpoint factory) are the console's and are **not** part of this contract.
- The manifest key `role = desktop` is optional and not used by Eclipse-shell, whose desktop runs inside the screen task rather than as a program. A package
  that has it implies `permission = shell`, and the manager tells the compositor (`MGR_SET_ROLE`) once the program has started; the compositor takes requests
  for that role only from the manager.

## Status

The desktop that implements this contract is [Eclipse-shell](https://github.com/MetalliumOS/Eclipse-shell), a Metro-style shell (start screen,
program list, action centre, Settings, Files, Terminal) on the [Eclipse-ui](https://github.com/MetalliumOS/Eclipse-ui) toolkit. It boots in QEMU with
`make run-window DESKTOP=../Eclipse-shell` and its programs are installed and started by default. Its own README and `ROADMAP.md` say what is built.
The older Windows-style desktop (compositor, taskbar, Start menu) that this document first described no longer exists.

## Touch (2026-12-06)

An input driver reports a finger as `TOUCH` words (kind 6, `proto::input::ev::TOUCH`; 5 is `FRONT`; `libs/metallium-input/src/driver.rs`, `touch_word`): one word per contact that changed. `code` = contact id (bits 0..3, 1..15; 0 is the mouse) | phase << 4 (0 down, 1 move, 2 up, 3 cancel) | pressure << 8; `value` = `x | y << 16`, each 0..32767 of the device's range, as for `MOVE`. The translator keeps which contacts are down and turns the words into `Event::Pointer` with `kind = Touch`, `id` = the contact, a `Down` that holds the left button, and `Cancel` (no `Up`) when the device takes a contact back; a move or an end for a contact that never went down is dropped. Gestures (tap, long press, pan, fling, pinch of two contacts) are the desktop's, through `Recognizer`. The input driver (`user/src/kbd.rs`) produces them from a virtio multitouch device (the Linux slot protocol: `ABS_MT_SLOT`, `ABS_MT_TRACKING_ID`, `ABS_MT_POSITION_X/Y`, `ABS_MT_PRESSURE`; a device is a touch device if it has `ABS_MT_SLOT`, and then reports no pointer): up to 10 fingers, contact id = slot + 1; a down is sent at the end of the frame (so it has its position), a repeated tracking id is the same finger, and a finger's moves not yet taken are replaced by its newest. Bit 9 of `INPUT_POLL`'s first reply word says a touch device is present (bit 8: a pointer is). `make touch-test` checks it under QEMU (a `virtio-multitouch-pci` device instead of the tablet, two fingers through QMP, the events a client gets from `INPUT_WAIT`). Not done: the USB path (`xhci.rs`) reports only pointers, a tty switch does not cancel fingers that are down, and nothing has been tried on a real touch controller.

