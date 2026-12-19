//! Package updates and rollback (runtime plan, phase 4): the rules, and the recovery that makes an update or a rollback survive an interruption.
//!
//! **Files** (in the program manager's `/data/programs`): `ID.map` the installed package (or, for a program from the system image, an update over it; without one the
//! system's package counts, through the `ID.sys` link), `ID.new` an update being put in place, `ID.old` the version before the last update, `ID.bad` a version being
//! rolled back from, `ID.trial` the version on trial after an update (its first run time; a crash loop then rolls it back), `ID.rb` a rollback under way (the version
//! being left), and `ID.data/` the program's data as it was before the update. Writing a file is atomic (the file system commits a rewritten file when it is closed),
//! and so is renaming one (the target must not exist).
//!
//! **An update** ([`update_plan`]): snapshot the data, write the trial note, write `ID.new`, move `ID.map` to `ID.old`, move `ID.new` to `ID.map`. **A rollback**: write
//! `ID.rb`, then [`recover_step`] does the rest, as it does after an interruption of either: it looks at what is there and says the one next step, until nothing is left
//! to do. Whatever the moment of the interruption, the result is the old version with its trial over, or the new one on trial, never a mixture; a rollback always ends.
use alloc::vec::Vec;
use core::cmp::Ordering;

/// Compare two versions of the manifest's form (`1.10.2`): number by number, a missing number counting as 0.
pub fn version_cmp(a: &str, b: &str) -> Ordering {
    let mut x = a.split('.');
    let mut y = b.split('.');
    loop {
        match (x.next(), y.next()) {
            (None, None) => return Ordering::Equal,
            (p, q) => {
                let (p, q) = (p.and_then(|s| s.parse::<u64>().ok()).unwrap_or(0), q.and_then(|s| s.parse::<u64>().ok()).unwrap_or(0));
                match p.cmp(&q) {
                    Ordering::Equal => {}
                    o => return o,
                }
            }
        }
    }
}

/// What the files of one program say (`V`: a version; the program manager reads it from each package's manifest).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Obs<V> {
    pub map: Option<V>,
    pub new: Option<V>,
    pub old: Option<V>,
    pub bad: bool,
    /// The version of the system image's package, if the program came from there (`ID.sys`).
    pub sys: Option<V>,
    pub trial: Option<V>,
    pub rb: Option<V>,
    pub snapshot: bool,
    pub data: bool,
}

impl<V: Clone> Obs<V> {
    /// The version that runs: the installed package, else the system's.
    pub fn current(&self) -> Option<V> {
        self.map.clone().or_else(|| self.sys.clone())
    }
}

/// One step of an update, a rollback or a recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Copy the program's data directory to `ID.data` (an empty directory when it has none).
    Snapshot,
    /// Write `ID.trial` with the new version.
    WriteTrial,
    /// Write the update as `ID.new`.
    WriteNew,
    RemoveNew,
    NewToMap,
    MapToOld,
    RemoveOld,
    MapToBad,
    RemoveBad,
    OldToMap,
    RemoveTrial,
    RemoveSnapshot,
    /// Delete the program's data directory (a rollback, before the snapshot takes its place).
    RemoveData,
    SnapshotToData,
    RemoveRb,
}

/// The steps of an update, in order, for a program whose files look like `o` (nothing under way: [`recover_step`] is `None`).
pub fn update_plan<V>(o: &Obs<V>) -> Vec<Step> {
    let mut v = Vec::new();
    if o.snapshot {
        v.push(Step::RemoveSnapshot);
    }
    v.push(Step::Snapshot); // (an empty one when the program has no data yet: a rollback then takes away what the new version wrote)
    v.push(Step::WriteTrial);
    v.push(Step::WriteNew);
    if o.map.is_some() {
        if o.old.is_some() {
            v.push(Step::RemoveOld);
        }
        v.push(Step::MapToOld);
    }
    v.push(Step::NewToMap);
    v
}

/// Whether a rollback has somewhere to go: a kept older version, or the system's package under an installed update.
pub fn can_roll_back<V>(o: &Obs<V>) -> bool {
    o.old.is_some() || (o.map.is_some() && o.sys.is_some())
}

/// The next step of a recovery (or of a rollback, once `ID.rb` is written), or `None` when the files are consistent.
pub fn recover_step<V: PartialEq + Clone>(o: &Obs<V>) -> Option<Step> {
    if let Some(from) = &o.rb {
        // a rollback: the version being left goes, the one before comes back, and the data as it was before the update
        if o.map.as_ref() == Some(from) {
            return Some(if o.bad { Step::RemoveBad } else { Step::MapToBad });
        }
        if o.map.is_none() && o.old.is_some() {
            return Some(Step::OldToMap);
        }
        if o.snapshot {
            return Some(if o.data { Step::RemoveData } else { Step::SnapshotToData });
        }
        if o.new.is_some() {
            return Some(Step::RemoveNew);
        }
        if o.trial.is_some() {
            return Some(Step::RemoveTrial);
        }
        if o.bad {
            return Some(Step::RemoveBad);
        }
        return Some(Step::RemoveRb);
    }
    if o.new.is_some() {
        // an update was cut short: before the installed package moved aside it is dropped; after, it is finished (it was checked before it was written)
        return Some(if o.map.is_some() { Step::RemoveNew } else { Step::NewToMap });
    }
    if let Some(t) = &o.trial {
        if o.current().as_ref() != Some(t) {
            return Some(Step::RemoveTrial); // (the update it was written for never got in place)
        }
    } else if o.snapshot {
        return Some(Step::RemoveSnapshot); // (a snapshot belongs to an update on trial)
    }
    if o.bad {
        return Some(Step::RemoveBad);
    }
    None
}
