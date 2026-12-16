//! Services: how an application finds a system service, and how a program offers one (runtime plan, phase 3: the capability-aware service registry).
//!
//! The registry is the program manager's. A program that *provides* a service says so in its manifest (`provides = NAME VERSION`); it makes the endpoint itself and registers it
//! ([`Services::provide`]). A program that wants to *use* one says so too (`uses = NAME MINIMUM-VERSION`); [`Services::connect`] asks the manager, which checks the declaration and the
//! version and hands over a send-only copy of the provider's endpoint, in a slot the SDK keeps to itself. An application cannot name a slot, cannot reach a service it did not declare
//! and cannot receive on a service's endpoint: the kernel enforces what the manager grants (rights on the capability), and the manager enforces the manifest.
//!
//! Failure and reconnection: a [`ServiceClient`] call that finds the provider gone (`-4`, or the slot revoked) asks the registry again once and retries on the new endpoint, so a
//! restarted provider is found again without the application doing anything; when no provider is running the call answers [`ServiceError::Unavailable`].
//!
//! The wire protocol of a service is the service's own (three words in, three out, as every endpoint here); the registry only checks names and versions.
use crate::ipc::{self, Endpoint};
use alloc::string::String;
use core::cell::Cell;

/// What an ability may ask the program manager, next to `ability::save` (`OP_SAVE` 9): see `progmgr.rs`.
const OP_SVC_REGISTER: u64 = 18;
const OP_SVC_CONNECT: u64 = 19;
/// The endpoint factory a provider is given (the same slot `permission = spawn` programs find theirs in).
const FACTORY_SLOT: u64 = 5;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ServiceError {
    /// The manifest does not declare it (`provides` / `uses`), or the provider's endpoint was refused.
    Refused,
    /// Nobody provides the service now (it is not running, or has not registered yet).
    Unavailable,
    /// The provider's version (here) is lower than the one asked for.
    Version(u32),
    /// The program is not run by the program manager, or the manager could not do it (no free slot, ...).
    Failed,
    /// The provider went away during the call and could not be found again.
    Dead,
}

fn pack(name: &str) -> (u64, u64) {
    let mut b = [0u8; 16];
    let n = name.len().min(16);
    b[..n].copy_from_slice(&name.as_bytes()[..n]);
    (u64::from_le_bytes(b[..8].try_into().unwrap()), u64::from_le_bytes(b[8..].try_into().unwrap()))
}

fn status(s: u64, w2: u64) -> ServiceError {
    match s {
        4 => ServiceError::Refused,
        10 => ServiceError::Unavailable,
        11 => ServiceError::Version(w2 as u32),
        _ => ServiceError::Failed,
    }
}

/// The registry, as an application sees it (`AppContext::services`).
#[derive(Clone, Copy)]
pub struct Services(pub(crate) ());

impl Services {
    /// Connect to the service `name`, which must be of at least `min_version` (and the manifest must say `uses = name N`, N at most that).
    pub fn connect(&self, name: &str, min_version: u32) -> Result<ServiceClient, ServiceError> {
        let c = ServiceClient { name: String::from(name), min: min_version, slot: Cell::new(0), version: Cell::new(0) };
        c.reconnect()?;
        Ok(c)
    }

    /// Offer the service `name` (the manifest must say `provides = name N`): makes the endpoint, hands the manager a copy that can send and pass on but not receive, registers it, and
    /// returns the endpoint to serve on (`recv` / `async_rt::recv`, answer calls with `ipc::reply`). The service lives as long as this program.
    pub fn provide(&self, name: &str) -> Result<Endpoint, ServiceError> {
        let ep = Endpoint::create(FACTORY_SLOT).map_err(|_| ServiceError::Failed)?;
        let slot = ipc::grant(ep.0, crate::env::parent(), 0b101).map_err(|_| ServiceError::Failed)?;
        let (a, b) = pack(name);
        match crate::call(crate::ability::PROGRAM_EP_SLOT, [OP_SVC_REGISTER | slot << 8, a, b]) {
            (0, r) if r[0] == 0 => Ok(ep),
            (0, r) => Err(status(r[0], r[2])),
            _ => Err(ServiceError::Failed),
        }
    }
}

/// A connection to a service, which finds the provider again when it was restarted.
pub struct ServiceClient {
    name: String,
    min: u32,
    slot: Cell<u64>,
    version: Cell<u32>,
}

impl ServiceClient {
    fn reconnect(&self) -> Result<(), ServiceError> {
        let old = self.slot.replace(0);
        if old != 0 {
            let _ = crate::revoke_self(old); // (the dead provider's slot: give it back)
        }
        let (a, b) = pack(&self.name);
        match crate::call(crate::ability::PROGRAM_EP_SLOT, [OP_SVC_CONNECT | (self.min as u64) << 16, a, b]) {
            (0, r) if r[0] == 0 => {
                self.slot.set(r[1]);
                self.version.set(r[2] as u32);
                Ok(())
            }
            (0, r) => Err(status(r[0], r[2])),
            _ => Err(ServiceError::Failed),
        }
    }

    /// The provider's version.
    pub fn version(&self) -> u32 {
        self.version.get()
    }

    fn dead(e: i64) -> bool {
        // -2: the slot no longer holds an endpoint (revoked), -4: the endpoint ended (the provider left)
        e == -2 || e == -4
    }

    /// Call the service (blocks the thread: see `call_async`). One reconnection is tried if the provider is gone.
    pub fn call(&self, w: [u64; 3]) -> Result<[u64; 3], ServiceError> {
        for attempt in 0..2 {
            match crate::call(self.slot.get(), w) {
                (0, r) => return Ok(r),
                (e, _) if Self::dead(e) && attempt == 0 => self.reconnect()?,
                (e, _) if Self::dead(e) => return Err(ServiceError::Dead),
                _ => return Err(ServiceError::Failed),
            }
        }
        Err(ServiceError::Dead)
    }

    /// Call the service without blocking the thread (`async_rt::call`). One reconnection is tried if the provider is gone.
    pub async fn call_async(&self, w: [u64; 3]) -> Result<[u64; 3], ServiceError> {
        for attempt in 0..2 {
            match crate::async_rt::call(self.slot.get(), w).await {
                Ok(r) => return Ok(r),
                Err(e) if Self::dead(e) && attempt == 0 => self.reconnect()?,
                Err(e) if Self::dead(e) => return Err(ServiceError::Dead),
                Err(_) => return Err(ServiceError::Failed),
            }
        }
        Err(ServiceError::Dead)
    }
}
