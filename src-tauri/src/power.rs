//! Keeps the Mac awake while the app works: a download, a reply being written, a folder task.
//!
//! One power assertion stands for everything that runs at once. It is taken with the first
//! [`Hold`] and given back with the last, and never stands while the person turned it off or the
//! battery is nearly empty. The display may still sleep.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Below this charge, and not plugged in, the Mac sleeps when it wants to.
const LOW_BATTERY_PERCENT: u8 = 15;
/// How often a running hold looks at the battery again.
const RECHECK_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Battery {
    percent: u8,
    plugged_in: bool,
}

impl Battery {
    fn is_low(self) -> bool {
        !self.plugged_in && self.percent < LOW_BATTERY_PERCENT
    }
}

/// What the operating system offers; replaced in tests.
trait System: Send + Sync {
    fn assert_awake(&self) -> Option<u32>;
    fn release(&self, id: u32);
    /// `None` on a Mac without a battery.
    fn battery(&self) -> Option<Battery>;
}

#[derive(Default)]
struct Held {
    enabled: bool,
    holds: usize,
    assertion: Option<u32>,
}

pub struct KeepAwake {
    system: Box<dyn System>,
    held: Mutex<Held>,
}

/// Work in progress. Dropping it, however the work ends, lets the Mac sleep again.
pub struct Hold(Arc<KeepAwake>);

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.change(|held| held.holds -= 1);
    }
}

impl KeepAwake {
    pub fn new(enabled: bool) -> Arc<Self> {
        Self::on(Box::new(native::Native), enabled)
    }

    fn on(system: Box<dyn System>, enabled: bool) -> Arc<Self> {
        Arc::new(Self { system, held: Mutex::new(Held { enabled, ..Held::default() }) })
    }

    pub fn hold(self: &Arc<Self>) -> Hold {
        self.change(|held| held.holds += 1);
        Hold(Arc::clone(self))
    }

    /// The person's setting. Takes effect on work that is already running.
    pub fn set_enabled(&self, enabled: bool) {
        self.change(|held| held.enabled = enabled);
    }

    /// Look at the battery again while something runs.
    pub async fn watch_battery(self: Arc<Self>) {
        loop {
            tokio::time::sleep(RECHECK_EVERY).await;
            self.change(|_| ());
        }
    }

    fn change(&self, change: impl FnOnce(&mut Held)) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        change(&mut held);
        let wanted = held.enabled && held.holds > 0 && !self.system.battery().is_some_and(Battery::is_low);
        match held.assertion {
            None if wanted => held.assertion = self.system.assert_awake(),
            Some(id) if !wanted => {
                self.system.release(id);
                held.assertion = None;
            }
            _ => {}
        }
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        let held = self.held.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let Some(id) = held.assertion.take() {
            self.system.release(id);
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod native {
    use std::ffi::{c_char, c_void, CStr};

    use super::{Battery, System};

    type CfRef = *const c_void;

    const UTF8: u32 = 0x0800_0100;
    const CF_NUMBER_SINT64: isize = 4;
    const LEVEL_ON: u32 = 255;
    const PREVENT_IDLE_SLEEP: &CStr = c"PreventUserIdleSystemSleep";

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(allocator: CfRef, text: *const c_char, encoding: u32) -> CfRef;
        fn CFRelease(object: CfRef);
        fn CFGetTypeID(object: CfRef) -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFArrayGetCount(array: CfRef) -> isize;
        fn CFArrayGetValueAtIndex(array: CfRef, index: isize) -> CfRef;
        fn CFDictionaryGetValue(dictionary: CfRef, key: CfRef) -> CfRef;
        fn CFNumberGetValue(number: CfRef, kind: isize, value: *mut c_void) -> u8;
        fn CFEqual(a: CfRef, b: CfRef) -> u8;
    }

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOPMAssertionCreateWithName(kind: CfRef, level: u32, name: CfRef, id: *mut u32) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
        fn IOPSCopyPowerSourcesInfo() -> CfRef;
        fn IOPSCopyPowerSourcesList(info: CfRef) -> CfRef;
        fn IOPSGetPowerSourceDescription(info: CfRef, source: CfRef) -> CfRef;
    }

    /// A CoreFoundation object this code owns.
    struct Owned(CfRef);

    impl Owned {
        fn new(object: CfRef) -> Option<Self> {
            (!object.is_null()).then_some(Self(object))
        }

        fn string(text: &CStr) -> Option<Self> {
            // SAFETY: `text` is NUL-terminated UTF-8 and is copied by the call.
            Self::new(unsafe { CFStringCreateWithCString(std::ptr::null(), text.as_ptr(), UTF8) })
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: a non-null object from a Create or Copy call, released once.
            unsafe { CFRelease(self.0) };
        }
    }

    /// The value of `key` in a power source's description. Borrowed from `description`.
    fn value(description: CfRef, key: &CStr) -> Option<CfRef> {
        let key = Owned::string(key)?;
        // SAFETY: `description` is a live CFDictionary with CFString keys.
        let found = unsafe { CFDictionaryGetValue(description, key.0) };
        (!found.is_null()).then_some(found)
    }

    fn number(description: CfRef, key: &CStr) -> Option<i64> {
        let found = value(description, key)?;
        // SAFETY: `found` is a live CFTypeRef; verify it is a CFNumber before reading its value.
        if unsafe { CFGetTypeID(found) != CFNumberGetTypeID() } {
            return None;
        }
        let mut out = 0_i64;
        // SAFETY: `found` was verified to be a CFNumber, and `out` holds 64 bits.
        let read = unsafe { CFNumberGetValue(found, CF_NUMBER_SINT64, (&raw mut out).cast()) };
        (read != 0).then_some(out)
    }

    fn is(description: CfRef, key: &CStr, expected: &CStr) -> bool {
        let (Some(found), Some(expected)) = (value(description, key), Owned::string(expected)) else {
            return false;
        };
        // SAFETY: both are live CoreFoundation objects.
        unsafe { CFEqual(found, expected.0) != 0 }
    }

    pub struct Native;

    impl System for Native {
        fn assert_awake(&self) -> Option<u32> {
            let kind = Owned::string(PREVENT_IDLE_SLEEP)?;
            let name = Owned::string(concat_cstr())?;
            let mut id = 0_u32;
            // SAFETY: two live CFStrings and a place for the id.
            let answer = unsafe { IOPMAssertionCreateWithName(kind.0, LEVEL_ON, name.0, &mut id) };
            if answer != 0 {
                tracing::warn!(answer, "could not keep the Mac awake");
                return None;
            }
            Some(id)
        }

        fn release(&self, id: u32) {
            // SAFETY: `id` came from `IOPMAssertionCreateWithName` and is released once.
            unsafe { IOPMAssertionRelease(id) };
        }

        fn battery(&self) -> Option<Battery> {
            // SAFETY: Copy calls give owned objects; what is read from them is borrowed while
            // they live, and the index stays below the count.
            unsafe {
                let info = Owned::new(IOPSCopyPowerSourcesInfo())?;
                let list = Owned::new(IOPSCopyPowerSourcesList(info.0))?;
                (0..CFArrayGetCount(list.0))
                    .map(|i| IOPSGetPowerSourceDescription(info.0, CFArrayGetValueAtIndex(list.0, i)))
                    .filter(|source| !source.is_null())
                    .find(|source| is(*source, c"Type", c"InternalBattery"))
                    .and_then(|source| {
                        let (now, full) = (number(source, c"Current Capacity")?, number(source, c"Max Capacity")?);
                        if full <= 0 {
                            return None;
                        }
                        Some(Battery {
                            percent: u8::try_from(now.checked_mul(100)?.checked_div(full)?.clamp(0, 100)).ok()?,
                            plugged_in: is(source, c"Power Source State", c"AC Power"),
                        })
                    })
            }
        }
    }

    /// What `pmset -g assertions` shows beside the process.
    fn concat_cstr() -> &'static CStr {
        const NAME: &str = concat!(protocol::brand_display!(), " is working\0");
        CStr::from_bytes_with_nul(NAME.as_bytes()).unwrap_or(c"working")
    }
}

#[cfg(not(target_os = "macos"))]
mod native {
    use super::{Battery, System};

    pub struct Native;

    impl System for Native {
        fn assert_awake(&self) -> Option<u32> {
            None
        }
        fn release(&self, _id: u32) {}
        fn battery(&self) -> Option<Battery> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Seen {
        next: u32,
        standing: Vec<u32>,
        battery: Option<Battery>,
    }

    struct Fake(Arc<Mutex<Seen>>);

    impl System for Fake {
        fn assert_awake(&self) -> Option<u32> {
            let mut seen = self.0.lock().unwrap();
            seen.next += 1;
            let id = seen.next;
            seen.standing.push(id);
            Some(id)
        }
        fn release(&self, id: u32) {
            let mut seen = self.0.lock().unwrap();
            let at = seen.standing.iter().position(|s| *s == id).expect("released once");
            seen.standing.remove(at);
        }
        fn battery(&self) -> Option<Battery> {
            self.0.lock().unwrap().battery
        }
    }

    fn fake() -> (Arc<KeepAwake>, Arc<Mutex<Seen>>) {
        let seen = Arc::new(Mutex::new(Seen::default()));
        (KeepAwake::on(Box::new(Fake(Arc::clone(&seen))), true), seen)
    }

    #[test]
    fn work_that_overlaps_shares_one_assertion_that_ends_with_the_last() {
        let (awake, seen) = fake();
        let standing = || seen.lock().unwrap().standing.len();
        let download = awake.hold();
        let reply = awake.hold();
        assert_eq!((standing(), seen.lock().unwrap().next), (1, 1));
        drop(download);
        assert_eq!(standing(), 1);
        drop(reply);
        assert_eq!(standing(), 0);

        // A task that panics gives its hold back too.
        let inner = Arc::clone(&awake);
        let crashed = std::thread::spawn(move || {
            let _hold = inner.hold();
            panic!("on purpose");
        });
        assert!(crashed.join().is_err());
        assert_eq!((standing(), seen.lock().unwrap().next), (0, 2));
    }

    #[test]
    fn the_setting_and_a_low_battery_end_an_assertion_that_stands() {
        let (awake, seen) = fake();
        let standing = || seen.lock().unwrap().standing.len();
        let battery = |percent, plugged_in| {
            seen.lock().unwrap().battery = Some(Battery { percent, plugged_in });
            awake.change(|_| ());
        };
        let _hold = awake.hold();
        awake.set_enabled(false);
        assert_eq!(standing(), 0);
        awake.set_enabled(true);
        assert_eq!(standing(), 1);

        battery(14, false);
        assert_eq!(standing(), 0);
        battery(14, true);
        assert_eq!(standing(), 1);
        battery(15, false);
        assert_eq!(standing(), 1);
    }

    /// The real calls, seen from outside the process.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_lists_the_assertion_while_it_is_held() {
        let listed = || {
            let out = std::process::Command::new("/usr/bin/pmset").args(["-g", "assertions"]).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let ours = format!("pid {}(", std::process::id());
            text.lines().any(|l| l.contains(&ours) && l.contains("PreventUserIdleSystemSleep"))
        };
        let native = native::Native;
        if let Some(battery) = native.battery() {
            assert!(battery.percent <= 100);
        }
        let id = native.assert_awake().expect("macOS grants it");
        assert!(listed());
        native.release(id);
        assert!(!listed());
    }
}
