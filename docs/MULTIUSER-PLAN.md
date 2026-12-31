# Accounts, sessions and ttys

The design notes on multiple users, kept to what is built. Encryption per user is in [ENCRYPTION.md](ENCRYPTION.md).

## Model
* A **user** is a name, a numeric id (never reused while the account exists), a role and a passphrase. There is no uid in the kernel.
* A **session** is the set of tasks one login started: the unit of isolation and of cleanup.
* **Processes** are isolated by capabilities, so two sessions that share none cannot see each other.
* **Files:** the VFS confines a session to its home (`/data/home/<name>`) with the mechanism programs use (`V_SCOPE`, with entry quotas that bind through every directory
  above); `/system` is read-only for everyone.

## The session service (`programs/src/bin/sessiond.rs`)
It keeps the accounts (`/data/accounts`: `uid:name:role`, no password hashes), logs users in by unlocking their encryption domain, starts **one program manager per
session** confined to the home, and on logout kills the session and locks the domain. Its doc comment has the protocol.

* **Roles:** 1 administrator, 0 user, 2 child. The first account is always the administrator and cannot be removed. Only an administrator creates more accounts. A child
  creates and removes no accounts.
* **Deleting:** `REMOVE` deletes the sender's own account, with its passphrase, and restarts the machine; an administrator may delete another account. It is written down
  first (`/data/accounts-remove`), so a deletion that was cut short is finished at the next start.
* **One session per user**, several users at once, one answer for an unknown name and a wrong passphrase.
* A home holds at most 768 entries (the data table has 1024 in all).
* It also keeps what the login screen needs before anybody is in: the system's look, the "USB control" switch, each account's "Internal storage access" switch and the
  network address an administrator set.

## Login screen
The desktop's lock screen (Metallium-window-service) is the login and first-boot screen: it makes the first account, asks for a locked volume's passphrase and says when
the volume is damaged (`docs/DESKTOP-INTERFACE.md`). The session service runs only in an image with a desktop; without one the console starts with no login.
A new account's recovery key is shown once when it is added from the desktop; it is not shown for the first account.

## TTYs
Each session draws into its own scanout buffer, and Ctrl+Alt+F1..F12 changes which one is in front.
* The display driver has a framebuffer per tty and `GPU_SCANOUT` shows one; `GPU_BIND` binds a task to one tty's buffer.
* The input driver sees keys first: it intercepts Ctrl+Alt+F1..F12, tells the display driver, and gives input only to the tasks of the tty in front (`INPUT_ASSIGN`).
  A hidden tty's polls are held (`IPC_DEFER`), so it does not spin.
* There are four ttys, or twelve in a kernel built with `METALLIUM_TTYS=12` on a machine with 96 MiB of RAM or more. A phone has no F-keys.
* Each tty has a console task (role 22); the conductor reaches them through the tty dispatcher (role 23).

## Recovery
The session service can replace a forgotten passphrase with the account's recovery key (`RESET`, then `SETPASS`); no screen offers that yet. Nothing is escrowed: an administrator cannot read another user's files.
Without the key the files are lost.

## Tests
`make session-test`, `session-test-encrypted`, `login-test DESKTOP=...`, `tty-test`, `table-test`. Run `session-test` with `DATA_MIB=64`: the default data disk fills up
first. Its two home-quota checks were failing on 2026-12-30.

## Not built
Per-user byte quotas, a recovery key for the first account and for the machine volume, using a recovery key from the login screen, and recovery-key and passphrase pages in Settings.
