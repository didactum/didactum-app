#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#include <stdatomic.h>
#include <stdint.h>

typedef void (*DidactumUnlockCallback)(void);
typedef NSApplicationTerminateReply (*DidactumTerminateIMP)(id, SEL, NSApplication *);

static _Atomic int32_t g_kiosk_locked = 0;
static _Atomic(DidactumUnlockCallback) g_unlock_callback = NULL;
/* Set only by the updater's own relaunch: the one terminate Kiosk Mode lets through. */
static _Atomic int32_t g_updater_exit = 0;
typedef void (*DidactumSleepCallback)(void);
static _Atomic(DidactumSleepCallback) g_sleep_callback = NULL;
static id<NSObject> g_sleep_observer = nil;

// AirDrop policy, pushed from Rust (`kiosk::AIRDROP_UI_BUNDLE_IDS`). Main thread only for the set.
static _Atomic int32_t g_kiosk_allow_airdrop = 1;
static NSSet<NSString *> *g_airdrop_ui_ids = nil;
static _Atomic int32_t g_airdrop_share_active = 0;
static uint64_t g_airdrop_share_generation = 0;
static const NSTimeInterval kAirDropShareTimeoutSec = 30.0;
static _Atomic int32_t g_airdrop_receive_active = 0;
static uint64_t g_airdrop_receive_generation = 0;
static const NSTimeInterval kAirDropReceiveTimeoutSec = 30.0;

/// Kiosk z-layer: in Classroom mode (AirDrop allowed), sit at `kCGDockWindowLevel + 1` (21) so
/// macOS Notification Center's AirDrop Accept/Decline banner (layer 23) draws and receives clicks
/// cleanly above Didactum while normal apps (0), floating panels (3) and the Dock (20) stay buried.
/// In Exam mode (AirDrop blocked), sit at `NSMainMenuWindowLevel - 1` (23).
int32_t didactum_kiosk_window_level_for_airdrop(int32_t allow_airdrop) {
    if (allow_airdrop != 0) {
        return (int32_t)CGWindowLevelForKey(kCGDockWindowLevelKey) + 1;
    }
    return (int32_t)(NSMainMenuWindowLevel - 1);
}

static NSWindowLevel didactum_kiosk_window_level(void) {
    return (NSWindowLevel)didactum_kiosk_window_level_for_airdrop(atomic_load(&g_kiosk_allow_airdrop));
}

static BOOL g_has_saved_state = NO;
static __weak NSWindow *g_main_window = nil;
static NSRect g_saved_frame;
static NSWindowStyleMask g_saved_style_mask = 0;
static NSWindowLevel g_saved_level = NSNormalWindowLevel;
static NSWindowCollectionBehavior g_saved_collection_behavior = NSWindowCollectionBehaviorDefault;
static BOOL g_saved_movable = YES;
static BOOL g_saved_close_hidden = NO;
static BOOL g_saved_miniaturize_hidden = NO;
static BOOL g_saved_zoom_hidden = NO;
static __weak NSResponder *g_saved_first_responder = nil;

static NSMutableArray<NSWindow *> *g_shield_windows = nil;
static NSMutableArray<id<NSObject>> *g_nc_observers = nil;
static NSMutableArray<id<NSObject>> *g_ws_observers = nil;

static BOOL g_terminate_guard_installed = NO;
static DidactumTerminateIMP g_orig_application_should_terminate = NULL;

static void didactum_run_on_main_sync(dispatch_block_t block) {
    if ([NSThread isMainThread]) {
        block();
    } else {
        dispatch_sync(dispatch_get_main_queue(), block);
    }
}

static void didactum_activate_app(void) {
    if (NSApp == nil) {
        return;
    }
#if defined(MAC_OS_VERSION_14_0) && MAC_OS_X_VERSION_MAX_ALLOWED >= MAC_OS_VERSION_14_0
    if (@available(macOS 14.0, *)) {
        [NSApp activate];
        return;
    }
#endif
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    [NSApp activateIgnoringOtherApps:YES];
#pragma clang diagnostic pop
}

static NSApplicationPresentationOptions didactum_kiosk_presentation_options(void) {
    NSApplicationPresentationOptions opts =
        NSApplicationPresentationHideDock |
        NSApplicationPresentationHideMenuBar |
        NSApplicationPresentationDisableProcessSwitching |
        NSApplicationPresentationDisableForceQuit |
        NSApplicationPresentationDisableSessionTermination |
        NSApplicationPresentationDisableHideApplication |
        NSApplicationPresentationDisableAppleMenu;

    NSOperatingSystemVersion ver = [[NSProcessInfo processInfo] operatingSystemVersion];
    if (ver.majorVersion >= 27) {
        // NSApplicationPresentationDisableScreenCornerInteractions (blocks Hot Corners on macOS 27+).
        opts |= (NSApplicationPresentationOptions)(1UL << 15);
    }
    return opts;
}

static void didactum_clear_shields(void) {
    if (g_shield_windows == nil) {
        return;
    }
    for (NSWindow *shield in g_shield_windows) {
        [shield orderOut:nil];
        [shield close];
    }
    [g_shield_windows removeAllObjects];
}

static void didactum_rebuild_shields(NSWindow *mainWin) {
    didactum_clear_shields();
    if (mainWin == nil) {
        return;
    }
    if (g_shield_windows == nil) {
        g_shield_windows = [NSMutableArray array];
    }

    NSScreen *mainScreen = mainWin.screen ?: [NSScreen mainScreen];
    // On notched displays, mainWin sits flush below safeAreaInsets.top so AppKit never pushes
    // its bottom off-screen. Cover the notch band itself with a non-activating black panel so
    // desktop wallpaper cannot peek out beside the camera housing.
    if (mainScreen != nil) {
        if (@available(macOS 12.0, *)) {
            CGFloat safeTop = mainScreen.safeAreaInsets.top;
            NSRect f = mainScreen.frame;
            if (safeTop > 0 && safeTop < f.size.height) {
                NSRect localNotchRect = NSMakeRect(0, f.size.height - safeTop, f.size.width, safeTop);
                NSRect globalNotchRect = NSMakeRect(f.origin.x, NSMaxY(f) - safeTop, f.size.width, safeTop);
                NSPanel *notchShield = [[NSPanel alloc]
                    initWithContentRect:localNotchRect
                              styleMask:(NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel)
                                backing:NSBackingStoreBuffered
                                  defer:NO
                                 screen:mainScreen];
                [notchShield setFrame:globalNotchRect display:YES];
                [notchShield setBackgroundColor:[NSColor blackColor]];
                [notchShield setOpaque:YES];
                [notchShield setHasShadow:NO];
                [notchShield setIgnoresMouseEvents:NO];
                [notchShield setMovable:NO];
                [notchShield setHidesOnDeactivate:NO];
                [notchShield setReleasedWhenClosed:NO];
                [notchShield setLevel:didactum_kiosk_window_level()];
                [notchShield setCollectionBehavior:(NSWindowCollectionBehaviorCanJoinAllSpaces |
                                                    NSWindowCollectionBehaviorStationary |
                                                    NSWindowCollectionBehaviorIgnoresCycle)];
                [notchShield orderFrontRegardless];
                [g_shield_windows addObject:notchShield];
            }
        }
    }

    for (NSScreen *screen in [NSScreen screens]) {
        if (mainScreen != nil && [screen isEqual:mainScreen]) {
            continue;
        }
        NSPanel *shield = [[NSPanel alloc]
            initWithContentRect:screen.frame
                      styleMask:(NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel)
                        backing:NSBackingStoreBuffered
                          defer:NO
                         screen:screen];
        [shield setFrame:screen.frame display:YES];
        [shield setBackgroundColor:[NSColor colorWithRed:0.05 green:0.06 blue:0.08 alpha:1.0]];
        [shield setOpaque:YES];
        [shield setHasShadow:NO];
        [shield setIgnoresMouseEvents:NO];
        [shield setMovable:NO];
        [shield setHidesOnDeactivate:NO];
        [shield setReleasedWhenClosed:NO];
        [shield setLevel:didactum_kiosk_window_level()];
        [shield setCollectionBehavior:(NSWindowCollectionBehaviorCanJoinAllSpaces |
                                       NSWindowCollectionBehaviorStationary |
                                       NSWindowCollectionBehaviorIgnoresCycle)];
        [shield orderFrontRegardless];
        [g_shield_windows addObject:shield];
    }
}

/// Whether a locked kiosk lets `bundleId` keep focus: only the AirDrop/notification helpers,
/// only while the educator allows AirDrop. Everything else is reclaimed at once.
static BOOL didactum_kiosk_may_yield_to(NSString *bundleId) {
    if (atomic_load(&g_kiosk_allow_airdrop) == 0 || bundleId == nil || g_airdrop_ui_ids == nil) {
        return NO;
    }
    return [g_airdrop_ui_ids containsObject:bundleId];
}

/// The frame the kiosk window should hold on `screen`: the whole screen minus the notch band
/// (safeAreaInsets.top), bottom edge flush with the screen's bottom. Mirrored by
/// `kiosk::fit_kiosk_frame` in Rust, which carries the unit tests.
static NSRect didactum_kiosk_target_frame_for_screen(NSScreen *screen) {
    NSRect f = screen.frame;
    if (@available(macOS 12.0, *)) {
        CGFloat safeTop = screen.safeAreaInsets.top;
        if (safeTop > 0 && safeTop < f.size.height) {
            f.size.height -= safeTop;
        }
    }
    return f;
}

/// Places `win` on its screen and undoes AppKit's constrainFrameRect: when it pushed a titled
/// window down (notch band, or a menu bar that is not hidden yet): the bottom never sits below
/// the screen's bottom edge.
static void didactum_kiosk_fit_window(NSWindow *win) {
    if (win == nil) {
        return;
    }
    NSScreen *screen = win.screen ?: [NSScreen mainScreen];
    if (screen == nil) {
        return;
    }
    NSRect target = didactum_kiosk_target_frame_for_screen(screen);
    [win setFrame:target display:YES animate:NO];
    NSRect actual = [win frame];
    if (actual.origin.y < screen.frame.origin.y) {
        CGFloat cut = screen.frame.origin.y - actual.origin.y;
        NSRect clamped = NSMakeRect(screen.frame.origin.x, screen.frame.origin.y, actual.size.width,
                                    fmax(200.0, actual.size.height - cut));
        [win setFrame:clamped display:YES animate:NO];
    }
}

static void didactum_reassert_kiosk_main_thread(void) {
    if (atomic_load(&g_kiosk_locked) == 0 || NSApp == nil) {
        return;
    }
    atomic_store(&g_airdrop_receive_active, 0);
    [NSApp setPresentationOptions:didactum_kiosk_presentation_options()];
    didactum_activate_app();

    NSWindowLevel level = didactum_kiosk_window_level();
    for (NSWindow *shield in g_shield_windows) {
        [shield setLevel:level];
        [shield orderFrontRegardless];
    }

    NSWindow *mainWin = g_main_window;
    if (mainWin != nil) {
        didactum_kiosk_fit_window(mainWin);
        [mainWin setLevel:level];
        [mainWin makeKeyAndOrderFront:nil];
    }

    // Keep any active file open/save panel above the kiosk window.
    for (NSWindow *w in [NSApp windows]) {
        if ([w isVisible] &&
            ([w isKindOfClass:[NSOpenPanel class]] || [w isKindOfClass:[NSSavePanel class]])) {
            [w setLevel:NSMainMenuWindowLevel];
            [w makeKeyAndOrderFront:nil];
        }
    }
}

/// Temporarily lowers the kiosk main window to `NSNormalWindowLevel` when an allowlisted macOS
/// AirDrop/notification helper takes focus (so layer-0 AirDrop sheets/dialogs render in front of
/// Didactum), then restores the kiosk layer when Didactum becomes active again or after a bounded
/// timeout.
static void didactum_airdrop_yield_window_main_thread(void) {
    if (atomic_load(&g_kiosk_locked) == 0 || atomic_load(&g_kiosk_allow_airdrop) == 0) {
        return;
    }
    NSWindow *mainWin = g_main_window;
    if (mainWin != nil) {
        [mainWin setLevel:NSNormalWindowLevel];
    }
    atomic_store(&g_airdrop_receive_active, 1);
    uint64_t generation = ++g_airdrop_receive_generation;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(kAirDropReceiveTimeoutSec * NSEC_PER_SEC)),
                   dispatch_get_main_queue(), ^{
        if (generation != g_airdrop_receive_generation || atomic_load(&g_airdrop_receive_active) == 0) {
            return;
        }
        if (atomic_load(&g_kiosk_locked) == 0) {
            atomic_store(&g_airdrop_receive_active, 0);
            return;
        }
        NSRunningApplication *front = [[NSWorkspace sharedWorkspace] frontmostApplication];
        pid_t selfPid = [[NSRunningApplication currentApplication] processIdentifier];
        if (front != nil && front.processIdentifier != selfPid &&
            didactum_kiosk_may_yield_to(front.bundleIdentifier)) {
            return;
        }
        didactum_reassert_kiosk_main_thread();
    });
}

static void didactum_remove_observers(void) {
    NSNotificationCenter *nc = [NSNotificationCenter defaultCenter];
    if (g_nc_observers != nil) {
        for (id<NSObject> token in g_nc_observers) {
            [nc removeObserver:token];
        }
        [g_nc_observers removeAllObjects];
    }

    NSNotificationCenter *wsNc = [[NSWorkspace sharedWorkspace] notificationCenter];
    if (g_ws_observers != nil) {
        for (id<NSObject> token in g_ws_observers) {
            [wsNc removeObserver:token];
        }
        [g_ws_observers removeAllObjects];
    }
}

static void didactum_register_observers(void) {
    didactum_remove_observers();

    if (g_nc_observers == nil) {
        g_nc_observers = [NSMutableArray array];
    }
    if (g_ws_observers == nil) {
        g_ws_observers = [NSMutableArray array];
    }

    NSNotificationCenter *nc = [NSNotificationCenter defaultCenter];
    NSNotificationCenter *wsNc = [[NSWorkspace sharedWorkspace] notificationCenter];
    NSOperationQueue *mainQueue = [NSOperationQueue mainQueue];

    // Elevate NSOpenPanel / NSSavePanel above kiosk window (level 24 > 23) so <input type="file"> works.
    id<NSObject> keyObs = [nc
        addObserverForName:NSWindowDidBecomeKeyNotification
                    object:nil
                     queue:mainQueue
                usingBlock:^(NSNotification *note) {
                    if (atomic_load(&g_kiosk_locked) == 0) {
                        return;
                    }
                    id obj = note.object;
                    if ([obj isKindOfClass:[NSOpenPanel class]] ||
                        [obj isKindOfClass:[NSSavePanel class]]) {
                        NSWindow *panel = (NSWindow *)obj;
                        [panel setLevel:NSMainMenuWindowLevel];
                        [panel orderFrontRegardless];
                    }
                }];
    [g_nc_observers addObject:keyObs];

    // Rebuild secondary shields & re-clamp main window when displays change.
    id<NSObject> screenObs = [nc
        addObserverForName:NSApplicationDidChangeScreenParametersNotification
                    object:nil
                     queue:mainQueue
                usingBlock:^(__unused NSNotification *note) {
                    if (atomic_load(&g_kiosk_locked) == 0) {
                        return;
                    }
                    NSWindow *mainWin = g_main_window;
                    if (mainWin != nil) {
                        didactum_kiosk_fit_window(mainWin);
                        didactum_rebuild_shields(mainWin);
                        [mainWin makeKeyAndOrderFront:nil];
                    }
                }];
    [g_nc_observers addObject:screenObs];

    // Re-assert kiosk lock if application resigns active while locked.
    id<NSObject> resignObs = [nc
        addObserverForName:NSApplicationDidResignActiveNotification
                    object:nil
                     queue:mainQueue
                usingBlock:^(__unused NSNotification *note) {
                    if (atomic_load(&g_kiosk_locked) == 0) {
                        return;
                    }
                    // The frontmost app is settled a moment after we resign; judge it then.
                    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(0.15 * NSEC_PER_SEC)),
                                   dispatch_get_main_queue(), ^{
                        if (atomic_load(&g_kiosk_locked) == 0) {
                            return;
                        }
                        NSRunningApplication *front = [[NSWorkspace sharedWorkspace] frontmostApplication];
                        pid_t selfPid = [[NSRunningApplication currentApplication] processIdentifier];
                        if (front != nil && front.processIdentifier != selfPid &&
                            didactum_kiosk_may_yield_to(front.bundleIdentifier)) {
                            didactum_airdrop_yield_window_main_thread();
                            return;
                        }
                        didactum_reassert_kiosk_main_thread();
                    });
                }];
    [g_nc_observers addObject:resignObs];

    // Restore kiosk window level immediately when Didactum becomes active again after an AirDrop prompt.
    id<NSObject> becomeActiveObs = [nc
        addObserverForName:NSApplicationDidBecomeActiveNotification
                    object:nil
                     queue:mainQueue
                usingBlock:^(__unused NSNotification *note) {
                    if (atomic_load(&g_kiosk_locked) == 0) {
                        return;
                    }
                    if (atomic_exchange(&g_airdrop_receive_active, 0) != 0 &&
                        atomic_load(&g_airdrop_share_active) == 0) {
                        NSWindow *mainWin = g_main_window;
                        if (mainWin != nil) {
                            [mainWin setLevel:didactum_kiosk_window_level()];
                        }
                    }
                }];
    [g_nc_observers addObject:becomeActiveObs];

    // Re-assert kiosk lock after system wake.
    id<NSObject> wakeObs = [wsNc
        addObserverForName:NSWorkspaceDidWakeNotification
                    object:nil
                     queue:mainQueue
                usingBlock:^(__unused NSNotification *note) {
                    if (atomic_load(&g_kiosk_locked) == 0) {
                        return;
                    }
                    NSWindow *mainWin = g_main_window;
                    if (mainWin != nil) {
                        didactum_rebuild_shields(mainWin);
                    }
                    didactum_reassert_kiosk_main_thread();
                }];
    [g_ws_observers addObject:wakeObs];

    // Re-assert kiosk lock if another application activates while locked.
    id<NSObject> activateObs = [wsNc
        addObserverForName:NSWorkspaceDidActivateApplicationNotification
                    object:nil
                     queue:mainQueue
                usingBlock:^(NSNotification *note) {
                    if (atomic_load(&g_kiosk_locked) == 0) {
                        return;
                    }
                    NSRunningApplication *activated = note.userInfo[NSWorkspaceApplicationKey];
                    pid_t selfPid = [[NSRunningApplication currentApplication] processIdentifier];
                    if (activated != nil && activated.processIdentifier != selfPid) {
                        if (didactum_kiosk_may_yield_to(activated.bundleIdentifier)) {
                            didactum_airdrop_yield_window_main_thread();
                            return;
                        }
                        dispatch_async(dispatch_get_main_queue(), ^{
                            didactum_reassert_kiosk_main_thread();
                        });
                    }
                }];
    [g_ws_observers addObject:activateObs];
}

static NSApplicationTerminateReply didactum_application_should_terminate(
    id self,
    SEL _cmd,
    NSApplication *sender
) {
    if (atomic_load(&g_kiosk_locked) != 0 && atomic_load(&g_updater_exit) == 0) {
        DidactumUnlockCallback cb = atomic_load(&g_unlock_callback);
        if (cb != NULL) {
            cb();
        }
        return NSTerminateCancel;
    }
    if (g_orig_application_should_terminate != NULL) {
        return g_orig_application_should_terminate(self, _cmd, sender);
    }
    return NSTerminateNow;
}

static void didactum_install_terminate_guard_main_thread(void) {
    if (g_terminate_guard_installed || NSApp == nil) {
        return;
    }
    id delegate = [NSApp delegate];
    if (delegate == nil) {
        return;
    }

    Class cls = object_getClass(delegate);
    if (cls == Nil) {
        return;
    }

    SEL sel = @selector(applicationShouldTerminate:);
    Method existing = class_getInstanceMethod(cls, sel);
    if (existing != NULL) {
        const char *typeEnc = method_getTypeEncoding(existing);
        BOOL added = class_addMethod(
            cls,
            sel,
            (IMP)didactum_application_should_terminate,
            typeEnc
        );
        if (added) {
            // Existing implementation came from a superclass; keep a pointer to it.
            g_orig_application_should_terminate =
                (DidactumTerminateIMP)method_getImplementation(existing);
        } else {
            g_orig_application_should_terminate = (DidactumTerminateIMP)method_setImplementation(
                existing,
                (IMP)didactum_application_should_terminate
            );
        }
    } else {
        NSString *types = [NSString stringWithFormat:@"%s@:@", @encode(NSApplicationTerminateReply)];
        class_addMethod(
            cls,
            sel,
            (IMP)didactum_application_should_terminate,
            types.UTF8String
        );
    }
    g_terminate_guard_installed = YES;
}

int32_t didactum_kiosk_is_main_thread(void) {
    return [NSThread isMainThread] ? 1 : 0;
}

int32_t didactum_kiosk_is_locked(void) {
    return atomic_load(&g_kiosk_locked);
}

void didactum_kiosk_set_unlock_callback(DidactumUnlockCallback cb) {
    atomic_store(&g_unlock_callback, cb);
}

/* The updater is exiting to relaunch a verified build: let that one terminate through. */
void didactum_kiosk_allow_updater_exit(int32_t allow) {
    atomic_store(&g_updater_exit, allow != 0 ? 1 : 0);
}

/* Seconds since the last keyboard, mouse or trackpad event in this login session. */
double didactum_system_idle_seconds(void) {
    CFTimeInterval idle = CGEventSourceSecondsSinceLastEventType(
        kCGEventSourceStateCombinedSessionState, kCGAnyInputEventType);
    return idle < 0 ? 0 : idle;
}

/* `cb` runs on the main thread when macOS announces it is about to sleep. Kept apart
 * from the Kiosk observers, which come and go with the lock: this one lives as long as
 * the app. Passing NULL removes it. */
void didactum_set_sleep_callback(DidactumSleepCallback cb) {
    atomic_store(&g_sleep_callback, cb);
    didactum_run_on_main_sync(^{
        NSNotificationCenter *wsNc = [[NSWorkspace sharedWorkspace] notificationCenter];
        if (g_sleep_observer != nil) {
            [wsNc removeObserver:g_sleep_observer];
            g_sleep_observer = nil;
        }
        if (cb == NULL) {
            return;
        }
        g_sleep_observer = [wsNc addObserverForName:NSWorkspaceWillSleepNotification
                                             object:nil
                                              queue:[NSOperationQueue mainQueue]
                                         usingBlock:^(__unused NSNotification *note) {
                                             DidactumSleepCallback current = atomic_load(&g_sleep_callback);
                                             if (current != NULL) {
                                                 current();
                                             }
                                         }];
    });
}

void didactum_kiosk_install_terminate_guard(void) {
    if (NSApp == nil) {
        return;
    }
    didactum_run_on_main_sync(^{
        didactum_install_terminate_guard_main_thread();
    });
}

int32_t didactum_kiosk_enter(void *ns_window_ptr) {
    if (ns_window_ptr == NULL || NSApp == nil) {
        return -1;
    }

    __block int32_t result = 0;
    didactum_run_on_main_sync(^{
        if (NSApp == nil) {
            result = -1;
            return;
        }
        NSWindow *win = (__bridge NSWindow *)ns_window_ptr;
        if (win == nil || ![win isKindOfClass:[NSWindow class]]) {
            result = -1;
            return;
        }

        didactum_install_terminate_guard_main_thread();

        NSResponder *savedResponder = [win firstResponder];
        if (!g_has_saved_state) {
            g_saved_frame = [win frame];
            g_saved_style_mask = [win styleMask];
            g_saved_level = [win level];
            g_saved_collection_behavior = [win collectionBehavior];
            g_saved_movable = [win isMovable];
            g_saved_first_responder = savedResponder;

            NSButton *closeBtn = [win standardWindowButton:NSWindowCloseButton];
            NSButton *miniBtn = [win standardWindowButton:NSWindowMiniaturizeButton];
            NSButton *zoomBtn = [win standardWindowButton:NSWindowZoomButton];
            g_saved_close_hidden = closeBtn ? [closeBtn isHidden] : NO;
            g_saved_miniaturize_hidden = miniBtn ? [miniBtn isHidden] : NO;
            g_saved_zoom_hidden = zoomBtn ? [zoomBtn isHidden] : NO;
            g_has_saved_state = YES;
        }

        g_main_window = win;
        atomic_store(&g_kiosk_locked, 1);

        [NSApp setPresentationOptions:didactum_kiosk_presentation_options()];

        // Keep Titled | FullSizeContentView (strip Closable | Miniaturizable | Resizable).
        // Do NOT use native macOS Space fullscreen (toggleFullScreen:).
        NSWindowStyleMask kioskMask = NSWindowStyleMaskTitled | NSWindowStyleMaskFullSizeContentView;
        [win setStyleMask:kioskMask];

        [[win standardWindowButton:NSWindowCloseButton] setHidden:YES];
        [[win standardWindowButton:NSWindowMiniaturizeButton] setHidden:YES];
        [[win standardWindowButton:NSWindowZoomButton] setHidden:YES];

        [win setMovable:NO];
        [win setCollectionBehavior:(NSWindowCollectionBehaviorCanJoinAllSpaces |
                                    NSWindowCollectionBehaviorStationary)];
        // Classroom mode sits at layer 21 (Dock + 1) so Notification Center's AirDrop banner (23)
        // stays visible and clickable; Exam mode sits at layer 23 (NSMainMenuWindowLevel - 1).
        [win setLevel:didactum_kiosk_window_level()];

        didactum_kiosk_fit_window(win);
        // HideDock | HideMenuBar settle on a later runloop pass; re-fit once they have, so
        // constrainFrameRect: no longer clamps against the old menu bar.
        dispatch_async(dispatch_get_main_queue(), ^{
            if (atomic_load(&g_kiosk_locked) != 0) {
                didactum_kiosk_fit_window(g_main_window);
            }
        });
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(0.25 * NSEC_PER_SEC)),
                       dispatch_get_main_queue(), ^{
            if (atomic_load(&g_kiosk_locked) != 0) {
                didactum_kiosk_fit_window(g_main_window);
            }
        });

        didactum_rebuild_shields(win);
        didactum_register_observers();

        didactum_activate_app();
        [win makeKeyAndOrderFront:nil];

        if (savedResponder != nil) {
            [win makeFirstResponder:savedResponder];
        }
    });

    return result;
}

int32_t didactum_kiosk_exit(void *ns_window_ptr) {
    if (NSApp == nil) {
        atomic_store(&g_kiosk_locked, 0);
        return 0;
    }
    __block int32_t result = 0;
    didactum_run_on_main_sync(^{
        atomic_store(&g_kiosk_locked, 0);
        atomic_store(&g_airdrop_receive_active, 0);

        didactum_remove_observers();
        didactum_clear_shields();

        if (NSApp != nil) {
            [NSApp setPresentationOptions:NSApplicationPresentationDefault];
        }

        NSWindow *win = (ns_window_ptr != NULL) ? (__bridge NSWindow *)ns_window_ptr : g_main_window;
        if (win != nil && [win isKindOfClass:[NSWindow class]] && g_has_saved_state) {
            NSResponder *currentResponder = [win firstResponder];
            NSResponder *responderToRestore = currentResponder ?: g_saved_first_responder;

            [win setStyleMask:g_saved_style_mask];
            [win setLevel:g_saved_level];
            [win setCollectionBehavior:g_saved_collection_behavior];
            [win setMovable:g_saved_movable];

            [[win standardWindowButton:NSWindowCloseButton] setHidden:g_saved_close_hidden];
            [[win standardWindowButton:NSWindowMiniaturizeButton] setHidden:g_saved_miniaturize_hidden];
            [[win standardWindowButton:NSWindowZoomButton] setHidden:g_saved_zoom_hidden];

            [win setFrame:g_saved_frame display:YES animate:NO];
            [win makeKeyAndOrderFront:nil];

            if (responderToRestore != nil) {
                [win makeFirstResponder:responderToRestore];
            }
        }

        g_has_saved_state = NO;
        g_main_window = nil;
        g_saved_first_responder = nil;
    });

    return result;
}

void didactum_kiosk_set_airdrop_policy(int32_t allow, const char *const *ids, size_t count) {
    NSMutableSet<NSString *> *set = [NSMutableSet setWithCapacity:count];
    for (size_t i = 0; ids != NULL && i < count; i++) {
        if (ids[i] != NULL) {
            [set addObject:[NSString stringWithUTF8String:ids[i]]];
        }
    }
    atomic_store(&g_kiosk_allow_airdrop, allow != 0 ? 1 : 0);
    NSSet<NSString *> *frozen = [set copy];
    if (NSApp == nil) {
        g_airdrop_ui_ids = frozen;
        return;
    }
    didactum_run_on_main_sync(^{
        g_airdrop_ui_ids = frozen;
        if (atomic_load(&g_kiosk_locked) != 0 && atomic_load(&g_airdrop_share_active) == 0) {
            NSWindowLevel level = didactum_kiosk_window_level();
            for (NSWindow *shield in g_shield_windows) {
                [shield setLevel:level];
            }
            NSWindow *mainWin = g_main_window;
            if (mainWin != nil && atomic_load(&g_airdrop_receive_active) == 0) {
                [mainWin setLevel:level];
            }
        }
    });
}

/* ---------------- sending a file over AirDrop ---------------- */

static void didactum_airdrop_share_finished_main_thread(void) {
    if (atomic_exchange(&g_airdrop_share_active, 0) == 0) {
        return;
    }
    if (atomic_load(&g_kiosk_locked) == 0) {
        return;
    }
    NSWindow *mainWin = g_main_window;
    if (mainWin != nil) {
        [mainWin setLevel:didactum_kiosk_window_level()];
    }
    didactum_reassert_kiosk_main_thread();
}

@interface DidactumAirDropShareDelegate : NSObject <NSSharingServiceDelegate>
@end

@implementation DidactumAirDropShareDelegate
- (void)sharingService:(__unused NSSharingService *)sharingService didShareItems:(__unused NSArray *)items {
    didactum_airdrop_share_finished_main_thread();
}

- (void)sharingService:(__unused NSSharingService *)sharingService
    didFailToShareItems:(__unused NSArray *)items
                  error:(__unused NSError *)error {
    didactum_airdrop_share_finished_main_thread();
}

- (NSWindow *)sharingService:(__unused NSSharingService *)sharingService
    sourceWindowForShareItems:(__unused NSArray *)items
          sharingContentScope:(__unused NSSharingContentScope *)sharingContentScope {
    return g_main_window ?: [NSApp keyWindow];
}
@end

// NSSharingService has no strong reference to its delegate.
static DidactumAirDropShareDelegate *g_airdrop_share_delegate = nil;
static NSSharingService *g_airdrop_share_service = nil;

/// Sends `path_utf8` with the AirDrop service only (never the share picker, which would offer
/// Notes, Mail and extensions). Returns 0 once the AirDrop sheet is up; -1 bad input,
/// -2 AirDrop unavailable (Wi-Fi/Bluetooth off), -3 refused in exam kiosk, -4 a share is open.
int32_t didactum_share_file_via_airdrop(const char *path_utf8) {
    if (path_utf8 == NULL || NSApp == nil) {
        return -1;
    }
    NSString *path = [NSString stringWithUTF8String:path_utf8];
    if (path == nil || ![[NSFileManager defaultManager] fileExistsAtPath:path]) {
        return -1;
    }
    __block int32_t result = 0;
    didactum_run_on_main_sync(^{
        BOOL locked = atomic_load(&g_kiosk_locked) != 0;
        if (locked && atomic_load(&g_kiosk_allow_airdrop) == 0) {
            result = -3;
            return;
        }
        if (atomic_load(&g_airdrop_share_active) != 0) {
            result = -4;
            return;
        }
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        NSSharingService *svc = [NSSharingService sharingServiceNamed:NSSharingServiceNameSendViaAirDrop];
#pragma clang diagnostic pop
        NSURL *url = [NSURL fileURLWithPath:path];
        if (svc == nil || ![svc canPerformWithItems:@[ url ]]) {
            result = -2;
            return;
        }
        if (g_airdrop_share_delegate == nil) {
            g_airdrop_share_delegate = [DidactumAirDropShareDelegate new];
        }
        svc.delegate = g_airdrop_share_delegate;
        g_airdrop_share_service = svc;
        atomic_store(&g_airdrop_share_active, 1);
        uint64_t generation = ++g_airdrop_share_generation;

        if (locked) {
            // Let the AirDrop sheet draw above the kiosk window until it finishes or times out.
            NSWindow *mainWin = g_main_window;
            if (mainWin != nil) {
                [mainWin setLevel:NSNormalWindowLevel];
            }
        }
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(kAirDropShareTimeoutSec * NSEC_PER_SEC)),
                       dispatch_get_main_queue(), ^{
            if (generation == g_airdrop_share_generation) {
                didactum_airdrop_share_finished_main_thread();
            }
        });
        [svc performWithItems:@[ url ]];
    });
    return result;
}
