#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#include <stdint.h>

// Dock icon: due-card badge and a two-item Dock menu. Everything here runs on the main thread;
// `didactum_dock_update` hops there itself. The badge carries a count only, never card text.

typedef void (*DidactumDockCallback)(int32_t action);

enum { DidactumDockActionReview = 1, DidactumDockActionContinue = 2 };

static DidactumDockCallback g_dock_callback = NULL;
static NSString *g_dock_review_title = nil;
static NSString *g_dock_continue_title = nil;
static BOOL g_dock_menu_attached = NO;

@interface DidactumDockTarget : NSObject
- (void)review:(id)sender;
- (void)continueLesson:(id)sender;
@end

@implementation DidactumDockTarget
- (void)review:(id)sender {
    (void)sender;
    if (g_dock_callback != NULL) {
        g_dock_callback(DidactumDockActionReview);
    }
}
- (void)continueLesson:(id)sender {
    (void)sender;
    if (g_dock_callback != NULL) {
        g_dock_callback(DidactumDockActionContinue);
    }
}
@end

static DidactumDockTarget *g_dock_target = nil;

static NSMenu *didactum_application_dock_menu(id self, SEL _cmd, NSApplication *sender) {
    (void)self;
    (void)_cmd;
    (void)sender;
    if (g_dock_review_title == nil && g_dock_continue_title == nil) {
        return nil;
    }
    NSMenu *menu = [[NSMenu alloc] initWithTitle:@""];
    menu.autoenablesItems = NO;
    if (g_dock_review_title != nil) {
        NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:g_dock_review_title
                                                      action:@selector(review:)
                                               keyEquivalent:@""];
        item.target = g_dock_target;
        [menu addItem:item];
    }
    if (g_dock_continue_title != nil) {
        NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:g_dock_continue_title
                                                      action:@selector(continueLesson:)
                                               keyEquivalent:@""];
        item.target = g_dock_target;
        [menu addItem:item];
    }
    return menu;
}

// The app delegate belongs to the windowing layer; the Dock menu hook is added to its class.
static void didactum_attach_dock_menu(void) {
    if (g_dock_menu_attached) {
        return;
    }
    id delegate = NSApp.delegate;
    if (delegate == nil) {
        return;
    }
    Class cls = object_getClass(delegate);
    SEL sel = @selector(applicationDockMenu:);
    if (class_addMethod(cls, sel, (IMP)didactum_application_dock_menu, "@@:@")) {
        g_dock_menu_attached = YES;
    }
}

void didactum_dock_install(DidactumDockCallback cb) {
    g_dock_callback = cb;
    if (g_dock_target == nil) {
        g_dock_target = [[DidactumDockTarget alloc] init];
    }
    didactum_attach_dock_menu();
}

static NSString *didactum_dock_string(const char *utf8) {
    if (utf8 == NULL) {
        return nil;
    }
    NSString *s = [NSString stringWithUTF8String:utf8];
    return s.length > 0 ? s : nil;
}

// NULL badge clears it; NULL titles leave that item out of the Dock menu.
void didactum_dock_update(const char *badge_utf8, const char *review_title_utf8,
                          const char *continue_title_utf8) {
    NSString *badge = didactum_dock_string(badge_utf8);
    NSString *review = didactum_dock_string(review_title_utf8);
    NSString *cont = didactum_dock_string(continue_title_utf8);
    dispatch_async(dispatch_get_main_queue(), ^{
        g_dock_review_title = review;
        g_dock_continue_title = cont;
        didactum_attach_dock_menu();
        [[NSApp dockTile] setBadgeLabel:badge];
    });
}
