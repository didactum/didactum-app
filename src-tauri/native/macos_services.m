#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#include <stdint.h>

typedef void (*DidactumServiceCallback)(int32_t mode, const char *text_utf8, const char *source_app_utf8);

static DidactumServiceCallback g_service_callback = NULL;
static id g_services_provider = nil;
static id<NSObject> g_ws_activate_observer = nil;
static id<NSObject> g_ws_deactivate_observer = nil;
static NSString *g_last_external_app_name = nil;

static NSString *didactum_clean_app_name(NSRunningApplication *app, pid_t self_pid, NSString *self_bundle_id) {
    if (app == nil) {
        return nil;
    }
    if (app.processIdentifier == self_pid) {
        return nil;
    }
    if (self_bundle_id != nil && app.bundleIdentifier != nil &&
        [app.bundleIdentifier isEqualToString:self_bundle_id]) {
        return nil;
    }
    NSString *name = [app.localizedName stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]];
    return name.length > 0 ? name : nil;
}

static void didactum_record_external_app(NSNotification *note) {
    NSRunningApplication *app = note.userInfo[NSWorkspaceApplicationKey];
    pid_t self_pid = [[NSRunningApplication currentApplication] processIdentifier];
    NSString *self_bundle = [[NSBundle mainBundle] bundleIdentifier];
    NSString *name = didactum_clean_app_name(app, self_pid, self_bundle);
    if (name != nil) {
        g_last_external_app_name = [name copy];
    }
}

static NSString *didactum_detect_source_app_name(void) {
    pid_t self_pid = [[NSRunningApplication currentApplication] processIdentifier];
    NSString *self_bundle = [[NSBundle mainBundle] bundleIdentifier];
    NSWorkspace *ws = [NSWorkspace sharedWorkspace];

    NSString *front = didactum_clean_app_name(ws.frontmostApplication, self_pid, self_bundle);
    if (front != nil) {
        return front;
    }

    NSString *menuOwner = didactum_clean_app_name(ws.menuBarOwningApplication, self_pid, self_bundle);
    if (menuOwner != nil) {
        return menuOwner;
    }

    if (g_last_external_app_name.length > 0) {
        return g_last_external_app_name;
    }

    // Fallback for cold-launch Services where Didactum activated before observers attached:
    // inspect front-to-back on-screen layer-0 window owner PIDs (never reads window titles / no TCC).
    CFArrayRef windowList = CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
        kCGNullWindowID
    );
    if (windowList != NULL) {
        CFIndex count = CFArrayGetCount(windowList);
        for (CFIndex i = 0; i < count; i++) {
            CFDictionaryRef info = (CFDictionaryRef)CFArrayGetValueAtIndex(windowList, i);
            if (info == NULL) {
                continue;
            }
            int layer = -1;
            CFNumberRef layerRef = CFDictionaryGetValue(info, kCGWindowLayer);
            if (layerRef != NULL) {
                CFNumberGetValue(layerRef, kCFNumberIntType, &layer);
            }
            if (layer != 0) {
                continue;
            }
            int ownerPid = 0;
            CFNumberRef pidRef = CFDictionaryGetValue(info, kCGWindowOwnerPID);
            if (pidRef != NULL) {
                CFNumberGetValue(pidRef, kCFNumberIntType, &ownerPid);
            }
            if (ownerPid <= 0 || ownerPid == self_pid) {
                continue;
            }
            NSRunningApplication *ownerApp = [NSRunningApplication runningApplicationWithProcessIdentifier:(pid_t)ownerPid];
            NSString *ownerName = didactum_clean_app_name(ownerApp, self_pid, self_bundle);
            if (ownerName != nil && ![ownerName isEqualToString:@"Dock"]) {
                CFRelease(windowList);
                return ownerName;
            }
        }
        CFRelease(windowList);
    }

    return nil;
}

static NSString *didactum_extract_pasteboard_text(NSPasteboard *pboard) {
    if (pboard == nil) {
        return nil;
    }
    NSString *text = [pboard stringForType:NSPasteboardTypeString];
    if (text == nil) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        text = [pboard stringForType:NSStringPboardType];
#pragma clang diagnostic pop
    }
    if (text == nil) {
        NSArray *objs = [pboard readObjectsForClasses:@[[NSString class]] options:nil];
        if (objs.count > 0 && [objs.firstObject isKindOfClass:[NSString class]]) {
            text = (NSString *)objs.firstObject;
        }
    }
    return text;
}

static void didactum_bring_to_front(void) {
    if (NSApp == nil) {
        return;
    }
#if defined(MAC_OS_VERSION_14_0) && MAC_OS_X_VERSION_MAX_ALLOWED >= MAC_OS_VERSION_14_0
    if (@available(macOS 14.0, *)) {
        [NSApp activate];
    } else
#endif
    {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        [NSApp activateIgnoringOtherApps:YES];
#pragma clang diagnostic pop
    }
    for (NSWindow *win in [NSApp windows]) {
        if ([win canBecomeMainWindow]) {
            [win makeKeyAndOrderFront:nil];
            break;
        }
    }
}

@interface DidactumServicesProvider : NSObject
- (void)makeFlashcardsFromSelection:(NSPasteboard *)pboard
                           userData:(NSString *)userData
                              error:(NSString **)error;
- (void)askDidactumFromSelection:(NSPasteboard *)pboard
                        userData:(NSString *)userData
                           error:(NSString **)error;
@end

@implementation DidactumServicesProvider

- (void)handleMode:(int32_t)mode
        pasteboard:(NSPasteboard *)pboard
             error:(NSString **)error {
    NSString *raw = didactum_extract_pasteboard_text(pboard);
    NSString *trimmed = [raw stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]];
    if (trimmed.length == 0) {
        if (error != NULL) {
            *error = @"No text was selected to send to Didactum.";
        }
        return;
    }

    NSString *sourceApp = didactum_detect_source_app_name();
    didactum_bring_to_front();

    if (g_service_callback != NULL) {
        const char *textUtf8 = [raw UTF8String];
        const char *sourceUtf8 = sourceApp != nil ? [sourceApp UTF8String] : NULL;
        if (textUtf8 != NULL) {
            g_service_callback(mode, textUtf8, sourceUtf8);
        }
    }
}

- (void)makeFlashcardsFromSelection:(NSPasteboard *)pboard
                           userData:(NSString *)userData
                              error:(NSString **)error {
    (void)userData;
    [self handleMode:0 pasteboard:pboard error:error];
}

- (void)askDidactumFromSelection:(NSPasteboard *)pboard
                        userData:(NSString *)userData
                           error:(NSString **)error {
    (void)userData;
    [self handleMode:1 pasteboard:pboard error:error];
}

@end

void didactum_services_install(DidactumServiceCallback cb) {
    g_service_callback = cb;

    void (^setup)(void) = ^{
        if (g_services_provider == nil) {
            g_services_provider = [[DidactumServicesProvider alloc] init];
        }
        if (NSApp != nil) {
            [NSApp setServicesProvider:g_services_provider];
        }
        NSNotificationCenter *wnc = [[NSWorkspace sharedWorkspace] notificationCenter];
        if (g_ws_activate_observer == nil) {
            g_ws_activate_observer = [wnc addObserverForName:NSWorkspaceDidActivateApplicationNotification
                                                      object:nil
                                                       queue:[NSOperationQueue mainQueue]
                                                  usingBlock:^(NSNotification *note) {
                didactum_record_external_app(note);
            }];
        }
        if (g_ws_deactivate_observer == nil) {
            g_ws_deactivate_observer = [wnc addObserverForName:NSWorkspaceDidDeactivateApplicationNotification
                                                        object:nil
                                                         queue:[NSOperationQueue mainQueue]
                                                    usingBlock:^(NSNotification *note) {
                didactum_record_external_app(note);
            }];
        }
    };

    if ([NSThread isMainThread]) {
        setup();
    } else {
        dispatch_sync(dispatch_get_main_queue(), setup);
    }
}
