//! Asking the user for a permission (`docs/PROGRAMS.md`, "Asking the user").
//!
//! An app gets the camera, the shared photos folder, notifications, the network, location, the microphone and contacts only when its manifest declares the
//! permission *and* the user allows it. The user is asked when the app asks ([`request`]): SystemUI shows the question over the app. A "no" can be asked again
//! once; after the second "no" the app is refused without a question (Settings, Apps, can still allow it). An app that does not ask never shows a question.
//!
//! The camera, photos and the network come with a program when it starts: when the user allows one of those, the program manager starts the app again (its
//! saved state kept, `AppContext::state`), and the new instance has it. Notifications, location, the microphone and contacts are checked when they are used.
use crate::ability::PROGRAM_EP_SLOT;

const OP_ASK: u64 = 58;
const E_REFUSED: u64 = 4;

/// The permissions the user is asked for, in the program manager's order (`metallium_map::ASKED`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Permission {
    Camera = 0,
    /// The shared photos and media folder (`permission = media`); without it the program's file area is its own folder.
    Photos = 1,
    Notifications = 2,
    Network = 3,
    Location = 4,
    Microphone = 5,
    Contacts = 6,
}

impl Permission {
    pub const ALL: [Permission; 7] = [Permission::Camera, Permission::Photos, Permission::Notifications, Permission::Network, Permission::Location, Permission::Microphone, Permission::Contacts];

    /// The permission with consent index `k`.
    pub fn from_index(k: usize) -> Option<Permission> {
        Self::ALL.get(k).copied()
    }

    /// What the question names: "use the camera", ...
    pub fn what(self) -> &'static str {
        ["use the camera", "see your photos and media", "send you notifications", "use the network", "know where the phone is", "use the microphone", "see your contacts"][self as usize]
    }

    /// The short name Settings lists.
    pub fn name(self) -> &'static str {
        ["Camera", "Photos and media", "Notifications", "Network", "Location", "Microphone", "Contacts"][self as usize]
    }
}

/// Where a permission stands for this program.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer {
    /// It has it (or the user allowed it and the app is being started again with it).
    Allowed,
    /// The user is being asked: ask again ([`check`]) in a moment.
    Asking,
    /// Not allowed, not declared, or not asked for yet ([`check`]).
    Refused,
}

fn ask(p: Permission, now: bool) -> Answer {
    match crate::call(PROGRAM_EP_SLOT, [OP_ASK | (p as u64) << 8 | (now as u64) << 16, 0, 0]) {
        (st, r) if st >= 0 && r[0] == 0 => {
            if r[1] == 1 {
                Answer::Allowed
            } else {
                Answer::Asking
            }
        }
        (_, r) if r[0] == E_REFUSED => Answer::Refused,
        _ => Answer::Refused,
    }
}

/// Ask the user for `p` (a question over the app, unless it was decided already). Returns at once: [`Answer::Asking`] while the question is up.
pub fn request(p: Permission) -> Answer {
    ask(p, true)
}

/// Where `p` stands, without asking the user.
pub fn check(p: Permission) -> Answer {
    ask(p, false)
}
