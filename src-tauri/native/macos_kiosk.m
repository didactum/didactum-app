#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#include <stdatomic.h>
#include <stdint.h>

typedef void (*DidactumUnlockCallback)(void);
typedef NSApplicationTerminateReply (*DidactumTerminateIMP)(id, SEL, NSApplication *);

static _Atomic int32_t g_kiosk_locked = 0;
static _Atomic(DidactumUnlockCallback) g_unlock_callback = NULL;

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
        [shield setLevel:(NSMainMenuWindowLevel - 1)];
        [shield setCollectionBehavior:(NSWindowCollectionBehaviorCanJoinAllSpaces |
                                       NSWindowCollectionBehaviorStationary |
                                       NSWindowCollectionBehaviorIgnoresCycle)];
        [shield orderFrontRegardless];
        [g_shield_windows addObject:shield];
    }
}

static void didactum_reassert_kiosk_main_thread(void) {
    if (atomic_load(&g_kiosk_locked) == 0 || NSApp == nil) {
        return;
    }
    [NSApp setPresentationOptions:didactum_kiosk_presentation_options()];
    didactum_activate_app();

    for (NSWindow *shield in g_shield_windows) {
        [shield setLevel:(NSMainMenuWindowLevel - 1)];
        [shield orderFrontRegardless];
    }

    NSWindow *mainWin = g_main_window;
    if (mainWin != nil) {
        NSScreen *targetScreen = mainWin.screen ?: [NSScreen mainScreen];
        if (targetScreen != nil) {
            [mainWin setFrame:targetScreen.frame display:YES animate:NO];
        }
        [mainWin setLevel:(NSMainMenuWindowLevel - 1)];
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
                        NSScreen *targetScreen = mainWin.screen ?: [NSScreen mainScreen];
                        if (targetScreen != nil) {
                            [mainWin setFrame:targetScreen.frame display:YES animate:NO];
                        }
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
                    dispatch_async(dispatch_get_main_queue(), ^{
                        didactum_reassert_kiosk_main_thread();
                    });
                }];
    [g_nc_observers addObject:resignObs];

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
    if (atomic_load(&g_kiosk_locked) != 0) {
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
        // Level 23 (NSMainMenuWindowLevel - 1) so NSOpenPanel/NSSavePanel can sit at 24 above us.
        [win setLevel:(NSMainMenuWindowLevel - 1)];

        NSScreen *targetScreen = win.screen ?: [NSScreen mainScreen];
        if (targetScreen != nil) {
            [win setFrame:targetScreen.frame display:YES animate:NO];
        }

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
