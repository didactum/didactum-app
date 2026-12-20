#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>
#import <IOKit/IOKitLib.h>

#include <stdatomic.h>
#include <stdint.h>
#include <time.h>

// Native macOS Force Touch haptics shim (AppKit + IOKit, CLT-only, ARC clean).
//
// C ABI:
//   int32_t didactum_haptics_available(void);
//     Returns 1 if an AppleActuatorDevice (Force Touch trackpad) is present in IOKit, else 0.
//
//   int32_t didactum_haptic_perform(int32_t kind);
//     kind: 0 = tick (NSHapticFeedbackPatternGeneric)
//           1 = snap (NSHapticFeedbackPatternAlignment)
//           2 = thud (NSHapticFeedbackPatternLevelChange)
//     Enforces a 40 ms minimum cooldown and acts as a safe no-op when Force Touch is absent.
//     Returns 1 if feedback was performed, 0 if no-op/throttled, -1 on invalid kind.

enum {
    DidactumHapticKindTick = 0,
    DidactumHapticKindSnap = 1,
    DidactumHapticKindThud = 2,
};

static const uint64_t kDidactumHapticCooldownNs = 40000000ULL; // 40 ms minimum cooldown
static _Atomic uint64_t g_didactum_last_haptic_ns = 0;

static uint64_t didactum_haptic_now_ns(void) {
    return clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
}

int32_t didactum_haptics_available(void) {
    CFMutableDictionaryRef matching = IOServiceMatching("AppleActuatorDevice");
    if (matching == NULL) {
        return 0;
    }

    io_iterator_t iter = IO_OBJECT_NULL;
    // IOServiceGetMatchingServices consumes one reference to `matching`.
    kern_return_t kr = IOServiceGetMatchingServices(kIOMainPortDefault, matching, &iter);
    if (kr != KERN_SUCCESS || iter == IO_OBJECT_NULL) {
        return 0;
    }

    int32_t found = 0;
    io_service_t service = IOIteratorNext(iter);
    if (service != IO_OBJECT_NULL) {
        found = 1;
        IOObjectRelease(service);
    }
    IOObjectRelease(iter);
    return found;
}

static BOOL didactum_haptic_try_acquire_cooldown(void) {
    uint64_t now = didactum_haptic_now_ns();
    uint64_t prev = atomic_load_explicit(&g_didactum_last_haptic_ns, memory_order_relaxed);
    for (;;) {
        if (prev != 0 && now >= prev && (now - prev) < kDidactumHapticCooldownNs) {
            return NO;
        }
        if (atomic_compare_exchange_weak_explicit(
                &g_didactum_last_haptic_ns,
                &prev,
                now,
                memory_order_acq_rel,
                memory_order_relaxed)) {
            return YES;
        }
    }
}

int32_t didactum_haptic_perform(int32_t kind) {
    NSHapticFeedbackPattern pattern;
    switch (kind) {
        case DidactumHapticKindTick:
            pattern = NSHapticFeedbackPatternGeneric;
            break;
        case DidactumHapticKindSnap:
            pattern = NSHapticFeedbackPatternAlignment;
            break;
        case DidactumHapticKindThud:
            pattern = NSHapticFeedbackPatternLevelChange;
            break;
        default:
            return -1;
    }

    // Safe no-op on desktops / MacBook Neo / machines without a Force Touch actuator.
    if (!didactum_haptics_available()) {
        return 0;
    }

    if (!didactum_haptic_try_acquire_cooldown()) {
        return 0;
    }

    void (^performBlock)(void) = ^{
        @autoreleasepool {
            id<NSHapticFeedbackPerformer> performer = [NSHapticFeedbackManager defaultPerformer];
            [performer performFeedbackPattern:pattern
                              performanceTime:NSHapticFeedbackPerformanceTimeNow];
        }
    };

    if ([NSThread isMainThread]) {
        performBlock();
    } else {
        dispatch_async(dispatch_get_main_queue(), performBlock);
    }
    return 1;
}
