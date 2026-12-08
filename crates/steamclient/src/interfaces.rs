//! The interface objects games get, one per version.
//!
//! A C++ interface object starts with a pointer to its method table. On
//! x86-64 Linux a method is a plain C function whose first argument is the
//! object (`this`), so a table of `extern "C"` functions is all it takes. Our
//! objects keep no state of their own (it all lives in [`crate::session`]),
//! so `this` goes unused.
//!
//! Each version is written as its methods' names in table order, taken from
//! the public Steamworks headers (`docs/steamclient.md` says how to list them
//! again). Each interface family has a list of the methods we implement, by
//! name. A name not in it gets [`zero`], which returns 0, `false`, a null
//! pointer or call handle 0 ("invalid").

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::sync::{Mutex, OnceLock};

use crate::{app_ticket, apps, client, friends, remote_storage, stats, user, utils};

/// A method table entry.
pub type Slot = *const ();

/// Our functions for an interface family's methods, by name.
pub type Code = &'static [(&'static str, Slot)];

/// An interface version: its methods in table order, and where their code is.
pub struct Version {
    pub name: &'static str,
    pub methods: &'static [&'static str],
    pub code: Code,
}

impl Version {
    pub const fn new(name: &'static str, methods: &'static [&'static str], code: Code) -> Version {
        Version { name, methods, code }
    }

    fn table(&self) -> Vec<Slot> {
        let code = |method: &str| self.code.iter().find(|(name, _)| *name == method).map(|(_, f)| *f);
        self.methods.iter().map(|m| code(m).unwrap_or(zero as Slot)).collect()
    }
}

/// Every version with methods of ours.
pub fn versions() -> impl Iterator<Item = &'static Version> {
    [
        client::VERSIONS,
        user::VERSIONS,
        apps::VERSIONS,
        utils::VERSIONS,
        friends::VERSIONS,
        app_ticket::VERSIONS,
        stats::VERSIONS,
        remote_storage::VERSIONS,
    ]
    .into_iter()
    .flatten()
}

/// Longer than any interface's table (`ISteamUGC` has 99 methods).
const NULL_OBJECT_METHODS: usize = 160;

#[repr(C)]
struct Object {
    vtable: *const Slot,
}

/// Objects already made, by version: leaked, so stored as addresses.
static OBJECTS: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);
static NULL_OBJECT: OnceLock<usize> = OnceLock::new();

/// The object for `version`, made on first use. Versions we have no table
/// for get an object whose methods all return 0. Never null unless `version` is.
///
/// # Safety
/// `version` must be null or a NUL-terminated string.
pub unsafe fn find(version: *const c_char) -> *mut c_void {
    if version.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: the caller promised a C string.
    let version = unsafe { CStr::from_ptr(version) }.to_string_lossy();
    get(&version)
}

pub fn get(version: &str) -> *mut c_void {
    let mut objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
    let objects = objects.get_or_insert_with(HashMap::new);
    if let Some(&object) = objects.get(version) {
        return object as *mut c_void;
    }
    let object = match versions().find(|v| v.name == version) {
        Some(v) => leak(v.table()),
        None => {
            log!("{version} is not implemented; its methods return nothing");
            *NULL_OBJECT.get_or_init(|| leak(vec![zero as Slot; NULL_OBJECT_METHODS]))
        }
    };
    objects.insert(version.to_owned(), object);
    object as *mut c_void
}

/// Makes an object around `table`, for good. Returns its address.
fn leak(table: Vec<Slot>) -> usize {
    let vtable = Box::leak(table.into_boxed_slice()).as_ptr();
    Box::leak(Box::new(Object { vtable })) as *mut Object as usize
}

/// The method for everything we don't implement. Extra arguments are
/// harmless: in the x86-64 System V convention the caller cleans up.
pub extern "C" fn zero() -> u64 {
    0
}

/// For unimplemented methods that return a string, where null could crash.
pub extern "C" fn empty_str() -> *const c_char {
    c"".as_ptr()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn versions_are_unique_and_fit_a_null_object() {
        let mut seen = HashSet::new();
        for v in versions() {
            assert!(seen.insert(v.name), "{} twice", v.name);
            assert!(v.methods.len() < NULL_OBJECT_METHODS);
            let names: HashSet<_> = v.methods.iter().collect();
            assert_eq!(names.len(), v.methods.len(), "a method twice in {}", v.name);
        }
    }

    #[test]
    fn every_implemented_method_is_in_its_family() {
        // Catches a misspelt name, which would silently return 0.
        for family in [
            client::VERSIONS,
            user::VERSIONS,
            apps::VERSIONS,
            utils::VERSIONS,
            friends::VERSIONS,
            app_ticket::VERSIONS,
            stats::VERSIONS,
            remote_storage::VERSIONS,
        ] {
            let listed: HashSet<_> = family.iter().flat_map(|v| v.methods.iter().copied()).collect();
            for (name, _) in family.iter().flat_map(|v| v.code.iter()) {
                assert!(listed.contains(name), "{name} is in no version of {}", family[0].name);
            }
        }
    }

    #[test]
    fn tables_follow_the_method_order() {
        let v = versions().find(|v| v.name == "SteamUser023").unwrap();
        let table = v.table();
        assert_eq!(table.len(), 33);
        assert_eq!(table[2], user::CODE.iter().find(|(n, _)| *n == "GetSteamID").unwrap().1);
        assert_eq!(table[3], zero as Slot);
    }
}
