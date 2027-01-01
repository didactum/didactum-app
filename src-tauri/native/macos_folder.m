// The system's folder picker. What it returns is the only way a folder reaches a task.

#import <AppKit/AppKit.h>
#include <limits.h>

typedef void (*didactum_folder_cb)(const char *path_utf8, void *ctx);

// Calls `cb` exactly once, on the main thread, with NULL when nothing was picked.
void didactum_pick_folder(didactum_folder_cb cb, void *ctx) {
    dispatch_async(dispatch_get_main_queue(), ^{
        NSOpenPanel *panel = [NSOpenPanel openPanel];
        panel.canChooseFiles = NO;
        panel.canChooseDirectories = YES;
        panel.canCreateDirectories = YES;
        panel.allowsMultipleSelection = NO;
        void (^done)(NSModalResponse) = ^(NSModalResponse response) {
            NSURL *url = response == NSModalResponseOK ? panel.URL : nil;
            cb(url != nil && url.isFileURL ? url.path.fileSystemRepresentation : NULL, ctx);
        };
        NSWindow *window = NSApp.mainWindow ?: NSApp.keyWindow;
        if (window != nil && window.attachedSheet == nil) {
            [panel beginSheetModalForWindow:window completionHandler:done];
        } else {
            [panel beginWithCompletionHandler:done];
        }
    });
}
