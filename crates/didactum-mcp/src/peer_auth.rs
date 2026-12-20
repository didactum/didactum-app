//! macOS Unix-domain socket (`control.sock`) peer code-signature authentication.
//!
//! Grounded directly in M0 Carrier Spike (`m0_carrier.md` §3, verified on macOS 27.2.1):
//! 1. Verify `getpeereid(fd)` (`euid == geteuid()`).
//! 2. Fetch `audit_token_t` (32 bytes) via `getsockopt(fd, SOL_LOCAL, LOCAL_PEERTOKEN)` to avoid
//!    PID-reuse TOCTOU races present in `LOCAL_PEERPID`.
//! 3. Resolve dynamic code object via `SecCodeCopyGuestWithAttributes(kSecGuestAttributeAudit)`
//!    and validate via `SecCodeCheckValidity(code, kSecCSStrictValidate, requirement)`.
//! 4. In unsigned / ad-hoc development builds, fall back cleanly to comparing the peer's
//!    `cdhash` (`kSecCodeInfoUnique` / `kSecCodeInfoCdHashes`) against an allowed `cdhash` set
//!    (e.g., the server's own binary `cdhash`).

#![allow(unsafe_code)]

use std::fmt;
#[cfg(unix)]
use std::os::fd::RawFd;

/// Policy used by a `control.sock` listener to authorize connecting peers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerAuthPolicy {
    /// Production policy: require `euid == geteuid()` AND strict `SecCodeCheckValidity` against
    /// a macOS code-signing requirement string (e.g. Team ID + bundle identifier).
    Requirement(String),
    /// Development / unsigned / ad-hoc build fallback: require `euid == geteuid()`, valid code
    /// object, and exact `cdhash` match against one of the allowed hex digests.
    AllowedCdHashes(Vec<String>),
    /// Require `euid == geteuid()` and valid `SecCodeCheckValidity` (accepting either the given
    /// requirement OR an allowed dev `cdhash` fallback).
    RequirementOrDevCdHash {
        requirement: String,
        allowed_cdhashes: Vec<String>,
    },
    /// Same-user + strict `SecCodeCheckValidity(kSecCSStrictValidate, nil)` (no specific Team ID
    /// pinned — useful for local self-PID checks and tests).
    SameUserStrictValid,
}

/// Verified cryptographic & kernel identity of a connected Unix socket peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPeer {
    pub euid: u32,
    pub egid: u32,
    pub pid: i32,
    /// Raw 32-byte macOS `audit_token_t` from `LOCAL_PEERTOKEN`.
    pub audit_token: [u8; 32],
    /// Code signing identifier (`kSecCodeInfoIdentifier`), when present.
    pub identifier: Option<String>,
    /// Apple Team ID (`kSecCodeInfoTeamIdentifier`), when present (None for ad-hoc builds).
    pub team_id: Option<String>,
    /// Lowercase hex `cdhash` (`kSecCodeInfoUnique`), when present.
    pub cdhash: Option<String>,
    /// True if authorized via a macOS signing requirement; false if authorized via dev `cdhash` fallback.
    pub matched_requirement: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerAuthError {
    GetPeerEidFailed(i32),
    UidMismatch { peer_euid: u32, expected_euid: u32 },
    PeerTokenFailed(i32),
    PeerTokenWrongLength(usize),
    SecCodeLookupFailed(i32),
    SecRequirementInvalid(i32),
    SecValidityFailed(i32),
    CdHashMismatch { peer_cdhash: Option<String> },
    UnsupportedPlatform,
}

impl fmt::Display for PeerAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GetPeerEidFailed(err) => write!(f, "getpeereid failed (errno={err})"),
            Self::UidMismatch {
                peer_euid,
                expected_euid,
            } => write!(
                f,
                "peer EUID mismatch: got {peer_euid}, expected {expected_euid}"
            ),
            Self::PeerTokenFailed(err) => {
                write!(f, "getsockopt(SOL_LOCAL, LOCAL_PEERTOKEN) failed (errno={err})")
            }
            Self::PeerTokenWrongLength(n) => {
                write!(f, "LOCAL_PEERTOKEN returned {n} bytes (expected 32)")
            }
            Self::SecCodeLookupFailed(st) => {
                write!(f, "SecCodeCopyGuestWithAttributes failed (OSStatus={st})")
            }
            Self::SecRequirementInvalid(st) => {
                write!(f, "SecRequirementCreateWithString failed (OSStatus={st})")
            }
            Self::SecValidityFailed(st) => {
                write!(f, "SecCodeCheckValidity failed (OSStatus={st})")
            }
            Self::CdHashMismatch { peer_cdhash } => {
                write!(
                    f,
                    "peer cdhash ({}) did not match any allowed dev cdhash",
                    peer_cdhash.as_deref().unwrap_or("<none>")
                )
            }
            Self::UnsupportedPlatform => {
                write!(f, "macOS peer code-signature auth is unavailable on this OS")
            }
        }
    }
}

impl std::error::Error for PeerAuthError {}

/// Verifies a connected Unix-domain socket descriptor using `getpeereid` + `LOCAL_PEERTOKEN`
/// (`32B audit_token_t`) + `SecCodeCopyGuestWithAttributes(kSecGuestAttributeAudit)` +
/// `SecCodeCheckValidity` (with optional `cdhash` fallback for unsigned/ad-hoc dev builds).
#[cfg(target_os = "macos")]
pub fn verify_peer_socket(
    fd: RawFd,
    policy: &PeerAuthPolicy,
) -> Result<VerifiedPeer, PeerAuthError> {
    macos::verify_peer_socket_impl(fd, policy)
}

#[cfg(not(target_os = "macos"))]
pub fn verify_peer_socket(
    _fd: RawFd,
    _policy: &PeerAuthPolicy,
) -> Result<VerifiedPeer, PeerAuthError> {
    Err(PeerAuthError::UnsupportedPlatform)
}

/// Returns the current process's own lowercase hex `cdhash` on macOS (useful for pinning dev
/// builds to self-matches).
#[cfg(target_os = "macos")]
pub fn self_cdhash() -> Result<Option<String>, PeerAuthError> {
    macos::self_cdhash_impl()
}

#[cfg(not(target_os = "macos"))]
pub fn self_cdhash() -> Result<Option<String>, PeerAuthError> {
    Err(PeerAuthError::UnsupportedPlatform)
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{PeerAuthError, PeerAuthPolicy, VerifiedPeer};
    use std::ffi::{c_char, c_int, c_void};
    use std::os::fd::RawFd;
    use std::ptr;

    // Verified directly against MacOSX.sdk/usr/include/sys/un.h on macOS 27.2.1:
    const SOL_LOCAL: c_int = 0;
    const LOCAL_PEERPID: c_int = 0x002;
    const LOCAL_PEERTOKEN: c_int = 0x006;

    // Verified directly against Security.framework headers on macOS 27.2.1:
    const K_SEC_CS_DEFAULT_FLAGS: u32 = 0;
    const K_SEC_CS_SIGNING_INFORMATION: u32 = 1 << 1;
    const K_SEC_CS_STRICT_VALIDATE: u32 = 1 << 4;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    type CFTypeRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFNumberRef = *const c_void;
    type SecCodeRef = *const c_void;
    type SecStaticCodeRef = *const c_void;
    type SecRequirementRef = *const c_void;
    type OSStatus = i32;
    type CFIndex = isize;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFAllocatorDefault: CFAllocatorRef;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;

        fn CFRelease(cf: CFTypeRef);
        fn CFDataCreate(
            allocator: CFAllocatorRef,
            bytes: *const u8,
            length: CFIndex,
        ) -> CFDataRef;
        fn CFDataGetLength(the_data: CFDataRef) -> CFIndex;
        fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
        fn CFDictionaryCreate(
            allocator: CFAllocatorRef,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: CFIndex,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFDictionaryRef;
        fn CFDictionaryGetValue(dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
        fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: CFIndex,
            encoding: u32,
        ) -> u8;
        fn CFNumberCreate(
            allocator: CFAllocatorRef,
            the_type: CFIndex,
            value_ptr: *const c_void,
        ) -> CFNumberRef;
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecGuestAttributeAudit: CFStringRef;
        static kSecGuestAttributePid: CFStringRef;
        static kSecCodeInfoIdentifier: CFStringRef;
        static kSecCodeInfoTeamIdentifier: CFStringRef;
        static kSecCodeInfoUnique: CFStringRef;

        fn SecCodeCopyGuestWithAttributes(
            host: SecCodeRef,
            attributes: CFDictionaryRef,
            flags: u32,
            guest: *mut SecCodeRef,
        ) -> OSStatus;
        fn SecCodeCheckValidity(
            code: SecCodeRef,
            flags: u32,
            requirement: SecRequirementRef,
        ) -> OSStatus;
        fn SecCodeCopyStaticCode(
            code: SecCodeRef,
            flags: u32,
            static_code: *mut SecStaticCodeRef,
        ) -> OSStatus;
        fn SecCodeCopySigningInformation(
            code: SecStaticCodeRef,
            flags: u32,
            information: *mut CFDictionaryRef,
        ) -> OSStatus;
        fn SecRequirementCreateWithString(
            text: CFStringRef,
            flags: u32,
            requirement: *mut SecRequirementRef,
        ) -> OSStatus;
    }

    struct CfGuard(CFTypeRef);

    impl Drop for CfGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    pub fn verify_peer_socket_impl(
        fd: RawFd,
        policy: &PeerAuthPolicy,
    ) -> Result<VerifiedPeer, PeerAuthError> {
        // 1. Check same-user EUID via getpeereid(2).
        let mut euid: libc::uid_t = 0;
        let mut egid: libc::gid_t = 0;
        let rc = unsafe { libc::getpeereid(fd, &mut euid, &mut egid) };
        if rc != 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
            return Err(PeerAuthError::GetPeerEidFailed(err));
        }
        let expected_euid = unsafe { libc::geteuid() };
        if euid != expected_euid {
            return Err(PeerAuthError::UidMismatch {
                peer_euid: euid,
                expected_euid,
            });
        }

        // 2. Fetch 32-byte audit_token_t via LOCAL_PEERTOKEN (TOCTOU-free vs PID reuse).
        let mut token = [0u8; 32];
        let mut token_len: libc::socklen_t = token.len() as libc::socklen_t;
        let rc_tok = unsafe {
            libc::getsockopt(
                fd,
                SOL_LOCAL,
                LOCAL_PEERTOKEN,
                token.as_mut_ptr().cast::<c_void>(),
                &mut token_len,
            )
        };
        if rc_tok != 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
            return Err(PeerAuthError::PeerTokenFailed(err));
        }
        if token_len as usize != 32 {
            return Err(PeerAuthError::PeerTokenWrongLength(token_len as usize));
        }

        // Best-effort diagnostic peer PID (audit_token_t also carries PID in slot 5).
        let mut pid: libc::pid_t = 0;
        let mut pid_len: libc::socklen_t = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        let _ = unsafe {
            libc::getsockopt(
                fd,
                SOL_LOCAL,
                LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast::<c_void>(),
                &mut pid_len,
            )
        };

        // 3. Resolve SecCodeRef from audit_token_t via kSecGuestAttributeAudit.
        let code_guard = copy_guest_from_audit_token(&token)?;
        let (identifier, team_id, cdhash) = extract_signing_info(code_guard.0);

        // 4. Enforce policy via SecCodeCheckValidity (+ dev cdhash fallback).
        let matched_requirement = match policy {
            PeerAuthPolicy::SameUserStrictValid => {
                check_validity(code_guard.0, None)?;
                true
            }
            PeerAuthPolicy::Requirement(req_str) => {
                check_validity(code_guard.0, Some(req_str))?;
                true
            }
            PeerAuthPolicy::AllowedCdHashes(allowed) => {
                check_validity(code_guard.0, None)?;
                if !cdhash_matches(cdhash.as_deref(), allowed) {
                    return Err(PeerAuthError::CdHashMismatch {
                        peer_cdhash: cdhash,
                    });
                }
                false
            }
            PeerAuthPolicy::RequirementOrDevCdHash {
                requirement,
                allowed_cdhashes,
            } => match check_validity(code_guard.0, Some(requirement)) {
                Ok(()) => true,
                Err(_) => {
                    // Fall back to strict base validity + pinned dev cdhash.
                    check_validity(code_guard.0, None)?;
                    if !cdhash_matches(cdhash.as_deref(), allowed_cdhashes) {
                        return Err(PeerAuthError::CdHashMismatch {
                            peer_cdhash: cdhash,
                        });
                    }
                    false
                }
            },
        };

        Ok(VerifiedPeer {
            euid,
            egid,
            pid,
            audit_token: token,
            identifier,
            team_id,
            cdhash,
            matched_requirement,
        })
    }

    pub fn self_cdhash_impl() -> Result<Option<String>, PeerAuthError> {
        let pid = unsafe { libc::getpid() };
        const K_CF_NUMBER_SINT32_TYPE: CFIndex = 3;
        let num = unsafe {
            CFNumberCreate(
                kCFAllocatorDefault,
                K_CF_NUMBER_SINT32_TYPE,
                (&pid as *const libc::pid_t).cast::<c_void>(),
            )
        };
        if num.is_null() {
            return Err(PeerAuthError::SecCodeLookupFailed(-1));
        }
        let _num_guard = CfGuard(num);
        let keys = [unsafe { kSecGuestAttributePid }];
        let vals = [num];
        let dict = unsafe {
            CFDictionaryCreate(
                kCFAllocatorDefault,
                keys.as_ptr(),
                vals.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        };
        if dict.is_null() {
            return Err(PeerAuthError::SecCodeLookupFailed(-1));
        }
        let _dict_guard = CfGuard(dict);
        let mut code: SecCodeRef = ptr::null();
        let status = unsafe {
            SecCodeCopyGuestWithAttributes(ptr::null(), dict, K_SEC_CS_DEFAULT_FLAGS, &mut code)
        };
        if status != 0 || code.is_null() {
            return Err(PeerAuthError::SecCodeLookupFailed(status));
        }
        let code_guard = CfGuard(code);
        let (_, _, cdhash) = extract_signing_info(code_guard.0);
        Ok(cdhash)
    }

    fn copy_guest_from_audit_token(token: &[u8; 32]) -> Result<CfGuard, PeerAuthError> {
        let data = unsafe {
            CFDataCreate(
                kCFAllocatorDefault,
                token.as_ptr(),
                token.len() as CFIndex,
            )
        };
        if data.is_null() {
            return Err(PeerAuthError::SecCodeLookupFailed(-1));
        }
        let _data_guard = CfGuard(data);

        let keys = [unsafe { kSecGuestAttributeAudit }];
        let vals = [data];
        let dict = unsafe {
            CFDictionaryCreate(
                kCFAllocatorDefault,
                keys.as_ptr(),
                vals.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        };
        if dict.is_null() {
            return Err(PeerAuthError::SecCodeLookupFailed(-1));
        }
        let _dict_guard = CfGuard(dict);

        let mut code: SecCodeRef = ptr::null();
        let status = unsafe {
            SecCodeCopyGuestWithAttributes(ptr::null(), dict, K_SEC_CS_DEFAULT_FLAGS, &mut code)
        };
        if status != 0 || code.is_null() {
            return Err(PeerAuthError::SecCodeLookupFailed(status));
        }
        Ok(CfGuard(code))
    }

    fn check_validity(code: SecCodeRef, requirement_str: Option<&str>) -> Result<(), PeerAuthError> {
        let _req_guard = match requirement_str {
            Some(text) => {
                let cf_text = unsafe {
                    CFStringCreateWithBytes(
                        kCFAllocatorDefault,
                        text.as_ptr(),
                        text.len() as CFIndex,
                        K_CF_STRING_ENCODING_UTF8,
                        0,
                    )
                };
                if cf_text.is_null() {
                    return Err(PeerAuthError::SecRequirementInvalid(-1));
                }
                let _text_guard = CfGuard(cf_text);
                let mut req: SecRequirementRef = ptr::null();
                let st = unsafe {
                    SecRequirementCreateWithString(cf_text, K_SEC_CS_DEFAULT_FLAGS, &mut req)
                };
                if st != 0 || req.is_null() {
                    return Err(PeerAuthError::SecRequirementInvalid(st));
                }
                Some(CfGuard(req))
            }
            None => None,
        };

        let req_ptr = _req_guard.as_ref().map_or(ptr::null(), |g| g.0);
        let status = unsafe { SecCodeCheckValidity(code, K_SEC_CS_STRICT_VALIDATE, req_ptr) };
        if status != 0 {
            return Err(PeerAuthError::SecValidityFailed(status));
        }
        Ok(())
    }

    fn extract_signing_info(code: SecCodeRef) -> (Option<String>, Option<String>, Option<String>) {
        let mut static_code: SecStaticCodeRef = ptr::null();
        let st = unsafe {
            SecCodeCopyStaticCode(code, K_SEC_CS_DEFAULT_FLAGS, &mut static_code)
        };
        if st != 0 || static_code.is_null() {
            return (None, None, None);
        }
        let static_guard = CfGuard(static_code);

        let mut info: CFDictionaryRef = ptr::null();
        let st2 = unsafe {
            SecCodeCopySigningInformation(static_guard.0, K_SEC_CS_SIGNING_INFORMATION, &mut info)
        };
        if st2 != 0 || info.is_null() {
            return (None, None, None);
        }
        let info_guard = CfGuard(info);

        let identifier = cf_dict_string(info_guard.0, unsafe { kSecCodeInfoIdentifier });
        let team_id = cf_dict_string(info_guard.0, unsafe { kSecCodeInfoTeamIdentifier });
        let cdhash = cf_dict_hex_data(info_guard.0, unsafe { kSecCodeInfoUnique });
        (identifier, team_id, cdhash)
    }

    fn cf_dict_string(dict: CFDictionaryRef, key: CFStringRef) -> Option<String> {
        let val = unsafe { CFDictionaryGetValue(dict, key) };
        if val.is_null() {
            return None;
        }
        let len = unsafe { CFStringGetLength(val) };
        let max_size = unsafe { CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) };
        if max_size < 0 {
            return None;
        }
        let mut buf = vec![0u8; (max_size as usize) + 1];
        let ok = unsafe {
            CFStringGetCString(
                val,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
            )
        };
        if ok == 0 {
            return None;
        }
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8(buf[..nul].to_vec()).ok()
    }

    fn cf_dict_hex_data(dict: CFDictionaryRef, key: CFStringRef) -> Option<String> {
        let val = unsafe { CFDictionaryGetValue(dict, key) };
        if val.is_null() {
            return None;
        }
        let len = unsafe { CFDataGetLength(val) };
        if len <= 0 {
            return None;
        }
        let ptr = unsafe { CFDataGetBytePtr(val) };
        if ptr.is_null() {
            return None;
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
        let mut hex = String::with_capacity(slice.len() * 2);
        for b in slice {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02x}");
        }
        Some(hex)
    }

    fn cdhash_matches(peer: Option<&str>, allowed: &[String]) -> bool {
        let Some(p) = peer else {
            return false;
        };
        allowed
            .iter()
            .any(|candidate| candidate.trim().eq_ignore_ascii_case(p))
    }
}
