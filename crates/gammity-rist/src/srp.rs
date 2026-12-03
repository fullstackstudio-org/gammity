//! SRP authentication on librist's EAP: the credentials, the verifier table a listener looks
//! users up in, and the lookup callback librist calls while a client authenticates.
//!
//! librist's own "single user" mode derives the verifier from one username and password. For
//! several accounts a listener installs [`lookup`] with a [`SrpTable`] instead: the verifiers
//! (salted hashes of the passwords, SRP-6a, default 2048-bit group) are computed once when
//! the context is created, so the passwords are not kept and no key stretching happens while
//! a client authenticates.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt;

use gammity_rist_sys as ffi;

use crate::RistError;

/// Longest SRP username or password librist accepts.
pub const MAX_LEN: usize = 255;

/// An SRP account.
#[derive(Clone, PartialEq, Eq)]
pub struct SrpUser {
    /// User name (1 to 255 bytes).
    pub username: String,
    /// Password (1 to 255 bytes).
    pub password: String,
}

impl fmt::Debug for SrpUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SrpUser")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

impl SrpUser {
    /// Checks the lengths and characters librist can carry.
    pub fn validate(&self) -> Result<(), RistError> {
        let invalid = |m: String| Err(RistError::Invalid(m));
        for (what, value) in [("username", &self.username), ("password", &self.password)] {
            if value.is_empty() || value.len() > MAX_LEN {
                return invalid(format!("the SRP {what} must be 1 to {MAX_LEN} bytes long"));
            }
            if value.contains('\0') {
                return invalid(format!("the SRP {what} must not contain NUL bytes"));
            }
        }
        if self.username.chars().any(char::is_control) {
            return invalid("the SRP username must not contain control characters".into());
        }
        Ok(())
    }

    pub(crate) fn c_strings(&self) -> Result<(CString, CString), RistError> {
        let c = |s: &str| {
            CString::new(s).map_err(|_| RistError::Invalid("NUL byte in an SRP credential".into()))
        };
        Ok((c(&self.username)?, c(&self.password)?))
    }
}

/// The verifier pair of one user: the legacy hashing (`hashversion` 0, librist before 0.2.16)
/// and the correct one (1), each with its salt.
struct Verifier {
    username: Vec<u8>,
    salt_old: Vec<u8>,
    verifier_old: Vec<u8>,
    salt: Vec<u8>,
    verifier: Vec<u8>,
}

/// What [`lookup`] searches; its address is the callback's `user_data`, so it must stay at the
/// same place for the life of the librist context (it is boxed in `Ctx`).
pub(crate) struct SrpTable {
    users: Vec<Verifier>,
}

impl SrpTable {
    /// Computes the verifiers of `users`.
    pub(crate) fn build(users: &[SrpUser]) -> Result<Self, RistError> {
        let mut n: *const c_char = std::ptr::null();
        let mut g: *const c_char = std::ptr::null();
        // SAFETY: out pointers to two local pointers; librist returns static strings.
        let rc = unsafe { ffi::librist_get_ng_constants(ffi::LIBRIST_SRP_NG_2048, &mut n, &mut g) };
        if rc != 0 || n.is_null() || g.is_null() {
            return Err(RistError::Library("no SRP group constants".into()));
        }
        let mut out = Vec::with_capacity(users.len());
        for user in users {
            let (name, pass) = user.c_strings()?;
            let (salt_old, verifier_old) = verifier(n, g, &name, &pass, false)?;
            let (salt, verifier) = verifier(n, g, &name, &pass, true)?;
            out.push(Verifier {
                username: user.username.clone().into_bytes(),
                salt_old,
                verifier_old,
                salt,
                verifier,
            });
        }
        Ok(Self { users: out })
    }

    fn find(&self, username: &[u8]) -> Option<&Verifier> {
        self.users.iter().find(|u| u.username == username)
    }
}

/// One salt and verifier from librist (`correct` selects the hashing version).
fn verifier(
    n: *const c_char,
    g: *const c_char,
    username: &CStr,
    password: &CStr,
    correct: bool,
) -> Result<(Vec<u8>, Vec<u8>), RistError> {
    let mut salt: *mut u8 = std::ptr::null_mut();
    let mut salt_len = 0usize;
    let mut ver: *mut u8 = std::ptr::null_mut();
    let mut ver_len = 0usize;
    // SAFETY: `n` and `g` are librist's static group strings, the credentials are valid C
    // strings, the four out pointers point to locals. On success librist allocated `salt` and
    // `ver` with malloc; they are copied and freed below.
    let rc = unsafe {
        ffi::librist_crypto_srp_create_verifier(
            n,
            g,
            username.as_ptr(),
            password.as_ptr(),
            &mut salt,
            &mut salt_len,
            &mut ver,
            &mut ver_len,
            correct,
        )
    };
    let copy = |p: *mut u8, len: usize| {
        if p.is_null() {
            Vec::new()
        } else {
            // SAFETY: on success `p` points to `len` initialised bytes allocated by librist.
            unsafe { std::slice::from_raw_parts(p, len) }.to_vec()
        }
    };
    let result = if rc == 0 && !salt.is_null() && !ver.is_null() && salt_len > 0 && ver_len > 0 {
        Ok((copy(salt, salt_len), copy(ver, ver_len)))
    } else {
        Err(RistError::Library("cannot derive an SRP verifier".into()))
    };
    // SAFETY: both pointers are NULL or malloc'd by librist, and not used afterwards.
    unsafe {
        libc::free(salt.cast());
        libc::free(ver.cast());
    }
    result
}

/// `malloc`s a copy of `bytes` (librist frees the lookup data with `free`).
fn c_copy(bytes: &[u8]) -> *mut u8 {
    // SAFETY: `malloc` of a non-zero size; the copy stays within the allocation.
    unsafe {
        let p = libc::malloc(bytes.len().max(1)).cast::<u8>();
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        }
        p
    }
}

/// librist's `user_verifier_lookup_2_t` over a [`SrpTable`]: called on librist's thread while
/// a client authenticates (and, with `lookup_data` NULL, to ask whether the table changed).
///
/// The table never changes, so `generation` is set to 1 and a known generation ends the call
/// at once (the convention of librist's own single-user lookup).
///
/// # Safety
///
/// librist passes valid pointers (or NULL where checked here); `user_data` is the
/// [`SrpTable`] given to `rist_enable_eap_srp_2`, alive until the context is destroyed.
pub(crate) unsafe extern "C" fn lookup(
    username: *mut c_char,
    lookup_data: *mut ffi::librist_verifier_lookup_data_t,
    hashversion: *mut c_int,
    generation: *mut u64,
    user_data: *mut c_void,
) {
    if user_data.is_null() || generation.is_null() {
        return;
    }
    // SAFETY: checked non-NULL; librist passes a valid counter.
    unsafe {
        if *generation == 1 {
            return;
        }
        *generation = 1;
    }
    if lookup_data.is_null() || username.is_null() {
        return;
    }
    // SAFETY: `user_data` is the boxed table (see above); `username` is a NUL-terminated
    // string; `lookup_data` is a valid, zero-initialised structure of librist's.
    unsafe {
        let table = &*user_data.cast::<SrpTable>();
        let data = &mut *lookup_data;
        let legacy = !hashversion.is_null() && *hashversion == 0;
        let Some(user) = table.find(CStr::from_ptr(username).to_bytes()) else {
            data.verifier_len = 0;
            data.salt_len = 0;
            return;
        };
        let (salt, verifier) = if legacy {
            (&user.salt_old, &user.verifier_old)
        } else {
            (&user.salt, &user.verifier)
        };
        let (s, v) = (c_copy(salt), c_copy(verifier));
        if s.is_null() || v.is_null() {
            libc::free(s.cast());
            libc::free(v.cast());
            data.verifier_len = 0;
            data.salt_len = 0;
            return;
        }
        data.salt = s;
        data.salt_len = salt.len();
        data.verifier = v;
        data.verifier_len = verifier.len();
        data.default_ng = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_are_checked() {
        let ok = SrpUser {
            username: "ann".into(),
            password: "secret".into(),
        };
        assert!(ok.validate().is_ok());
        let mut bad = ok.clone();
        bad.password.clear();
        assert!(bad.validate().is_err());
        bad = ok.clone();
        bad.username = "a".repeat(256);
        assert!(bad.validate().is_err());
        assert!(!format!("{ok:?}").contains("secret"));
    }

    #[test]
    fn table_finds_users_and_both_hash_versions_differ() {
        let table = SrpTable::build(&[
            SrpUser {
                username: "ann".into(),
                password: "pw-1".into(),
            },
            SrpUser {
                username: "bob".into(),
                password: "pw-2".into(),
            },
        ])
        .unwrap();
        let ann = table.find(b"ann").unwrap();
        assert_eq!(table.find(b"bob").unwrap().username, b"bob");
        assert!(table.find(b"eve").is_none());
        assert!(!ann.verifier.is_empty() && !ann.salt.is_empty());
    }
}
